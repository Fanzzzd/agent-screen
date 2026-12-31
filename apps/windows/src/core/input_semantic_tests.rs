use super::WindowsCore;
use super::handover::Transfer;
use super::semantic_mock::{SAMPLE_PID, SemanticMockBackend};
use super::tests::{create_default_display, to_params};
use crate::win::ccd::ScreenRect;
use agent_screen_mcp::protocol::{
    DisplayOnlyRequest, DragRequest, ElementActionRequest, KeyRequest, MouseButtonRequest,
    MoveRequest, ScrollRequest, WindowStateRequest,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

fn element_action_req(display_id: i64, element: i64, action: &str) -> ElementActionRequest {
    ElementActionRequest {
        display_id,
        window_id: 9001,
        element,
        action: action.into(),
        value: None,
        real_input: None,
        root: None,
        max_depth: None,
        purpose: None,
        expect_seconds: None,
    }
}

#[test]
fn a_window_without_uia_can_still_return_its_picture() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display = create_default_display(&core, 1, "no-uia");
    backend.state.lock().uia_trees.clear();
    let mut request = WindowStateRequest {
        display_id: display["displayId"].as_i64().unwrap(),
        window_id: 9001,
        root: None,
        max_depth: None,
        image: None,
    };
    let reply = core
        .dispatch(1, "windowState", &to_params(&request))
        .unwrap();
    assert!(reply["data"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(reply.contains_key("treeError") && !reply.contains_key("tree"));
    request.image = Some(false);
    let error = core
        .dispatch(1, "windowState", &to_params(&request))
        .unwrap_err();
    assert_eq!(error.code, "tree_unavailable");
}

#[test]
fn a_drag_learns_where_its_element_shows() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 1, "uia-place")["displayId"]
        .as_i64()
        .unwrap();
    let read = WindowStateRequest {
        display_id,
        window_id: 9001,
        root: None,
        max_depth: None,
        image: Some(false),
    };
    let state = core.dispatch(1, "windowState", &to_params(&read)).unwrap();
    let tree = state["tree"].as_str().unwrap();
    assert!(tree.contains("at (250,240) 300×40"), "{tree}");
    let locate = |list: ScreenRect| {
        backend.state.lock().uia_around = vec![list];
        let request = element_action_req(display_id, 3, "locate");
        core.dispatch(1, "elementAction", &to_params(&request))
    };

    let whole = serde_json::json!([250.0, 240.0, 300.0, 40.0]);
    let place = locate(ScreenRect::new(2660, -900, 300, 200)).unwrap();
    assert_eq!([&place["at"], &place["shown"]], [&whole, &whole]);
    let half = locate(ScreenRect::new(2660, -840, 300, 200)).unwrap();
    assert_eq!(half["at"], whole);
    assert_eq!(
        half["shown"],
        serde_json::json!([250.0, 250.0, 300.0, 20.0])
    );
    let hidden = locate(ScreenRect::new(2660, -500, 300, 200)).unwrap_err();
    assert!(hidden.message.contains("out of view"));
    assert!(backend.state.lock().post_clicks.is_empty());
}

#[test]
fn uia_window_state_and_element_actions_cover_patterns_fallback_and_passwords() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 1, "uia-s")["displayId"]
        .as_i64()
        .unwrap();

    // 1. windowState renders tree, redacts passwords, includes cropped PNG.
    let state = core
        .dispatch(
            1,
            "windowState",
            &to_params(&WindowStateRequest {
                display_id,
                window_id: 9001,
                root: None,
                max_depth: None,
                image: None,
            }),
        )
        .unwrap();
    let tree = state["tree"].as_str().unwrap();
    assert!(tree.contains("[1] button \"Submit\""));
    assert!(tree.contains("[2] custom \"CanvasTile\""));
    assert!(tree.contains("[3] textfield \"Notes\" value=\"hello notes\""));
    assert!(tree.contains("[4] textfield \"Password\" password"));
    assert!(!tree.contains("topsecret"));
    assert_eq!(state["mimeType"], "image/png");
    assert!(state["data"].as_str().is_some_and(|s| !s.is_empty()));

    // 2. Semantic press invokes UIA InvokePattern directly.
    let press_ok = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 1, "press")),
        )
        .unwrap();
    assert_eq!(press_ok["route"], "uia");

    // 3. Semantic press on CanvasTile [2] has no UIA pattern -> falls back to coordinate click.
    let fallback = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 2, "press")),
        )
        .unwrap();
    assert_eq!(fallback["route"], "post_message");
    assert!(
        fallback["note"]
            .as_str()
            .unwrap()
            .contains("clicked its center")
    );
    assert_eq!(backend.state.lock().post_clicks.len(), 1);

    core.dispatch(
        1,
        "windowState",
        &to_params(&WindowStateRequest {
            display_id,
            window_id: 9001,
            root: None,
            max_depth: None,
            image: Some(false),
        }),
    )
    .unwrap();
    // 4. read_text returns text + selected; password field refuses read_text when restricted.
    let read = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 3, "read_text")),
        )
        .unwrap();
    assert_eq!(read["text"], "hello notes");
    assert_eq!(read["selected"], "notes");

    let pw_err = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 4, "read_text")),
        )
        .unwrap_err();
    assert_eq!(pw_err.code, "forbidden");

    // 5. increment on slider [5] without RangeValue MUST NOT fall back to clicking.
    let inc_err = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 5, "increment")),
        )
        .unwrap_err();
    assert_eq!(inc_err.code, "failed");
    assert_eq!(backend.state.lock().post_clicks.len(), 1);

    // 6. Stale element index fails with not_found.
    let stale = core
        .dispatch(
            1,
            "elementAction",
            &to_params(&element_action_req(display_id, 99, "press")),
        )
        .unwrap_err();
    assert_eq!(stale.code, "not_found");
}

#[test]
fn extended_post_message_gestures_and_cursor_position_tracking_work() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 2, "pm-s")["displayId"]
        .as_i64()
        .unwrap();

    // Before first pointer action: cursorPosition reports onDisplay = false.
    let before = core
        .dispatch(
            2,
            "cursorPosition",
            &to_params(&DisplayOnlyRequest { display_id }),
        )
        .unwrap();
    assert_eq!(before["onDisplay"], false);

    // move + cursorPosition + mouseDown/mouseUp (reusing tracked pos) + scroll + in-window drag.
    let mv = core
        .dispatch(
            2,
            "move",
            &to_params(&MoveRequest {
                display_id,
                x: 200.0,
                y: 180.0,
                modifiers: vec![],
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(mv["route"], "post_message");

    // Modified move is rejected rather than silently dropping modifiers.
    let mv_mod_err = core
        .dispatch(
            2,
            "move",
            &to_params(&MoveRequest {
                display_id,
                x: 200.0,
                y: 180.0,
                modifiers: vec!["shift".into()],
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(mv_mod_err.code, "invalid");

    let at = core
        .dispatch(
            2,
            "cursorPosition",
            &to_params(&DisplayOnlyRequest { display_id }),
        )
        .unwrap();
    assert_eq!(at["x"], 200.0);
    assert_eq!(at["y"], 180.0);

    let btn_req = MouseButtonRequest {
        display_id,
        modifiers: vec![],
        real_input: false,
        x: None,
        y: None,
        purpose: None,
        expect_seconds: None,
    };
    core.dispatch(2, "mouseDown", &to_params(&btn_req)).unwrap();
    // A release outside the pressed window still reaches it.
    let held = backend.state.lock().post_buttons[0].0;
    let outside = MouseButtonRequest {
        x: Some(1900.0),
        y: Some(1060.0),
        ..btn_req
    };
    let up = core.dispatch(2, "mouseUp", &to_params(&outside)).unwrap();
    assert_eq!(up["windowId"], held);
    assert_eq!(backend.state.lock().post_buttons[1].0, held);
    let gone = core.dispatch(2, "mouseUp", &to_params(&outside));
    assert_eq!(gone.unwrap_err().code, "not_found");
    core.dispatch(
        2,
        "scroll",
        &to_params(&ScrollRequest {
            display_id,
            x: 200.0,
            y: 180.0,
            delta_x: 0.0,
            delta_y: -3.0,
            modifiers: vec![],
            purpose: None,
            expect_seconds: None,
        }),
    )
    .unwrap();
    let dr = core
        .dispatch(
            2,
            "drag",
            &to_params(&DragRequest {
                display_id,
                from_x: 150.0,
                from_y: 150.0,
                to_x: 350.0,
                to_y: 250.0,
                modifiers: vec![],
                real_input: false,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    assert_eq!(dr["route"], "post_message");

    let st = backend.state.lock();
    assert_eq!(st.post_moves.len(), 1);
    assert_eq!(st.post_buttons.len(), 2);
    assert_eq!(st.post_scrolls.len(), 1);
    assert_eq!(st.post_drags.len(), 1);
}

#[test]
fn modified_scroll_waits_for_a_loan_and_posts_nothing() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 4, "mod-scroll")["displayId"]
        .as_i64()
        .unwrap();

    let scroll_with = |modifier: &str| {
        core.dispatch(
            4,
            "scroll",
            &to_params(&ScrollRequest {
                display_id,
                x: 120.0,
                y: 120.0,
                delta_x: 0.0,
                delta_y: 2.0,
                modifiers: vec![modifier.into()],
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err()
    };
    assert_eq!(scroll_with("altgr").code, "invalid");
    assert_eq!(scroll_with("ctrl").code, "input_pending");
    assert!(backend.state.lock().post_scrolls.is_empty());
}

#[test]
fn protected_app_blocks_semantic_uia_even_with_real_input_and_rejects_split_send_input_button() {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 6, "prot-uia-s")["displayId"]
        .as_i64()
        .unwrap();

    // Populate element table while unprotected, then mark the process as Protected.
    core.dispatch(
        6,
        "windowState",
        &to_params(&WindowStateRequest {
            display_id,
            window_id: 9001,
            root: None,
            max_depth: None,
            image: Some(false),
        }),
    )
    .unwrap();
    backend.state.lock().process_names.insert(
        SAMPLE_PID,
        r"C:\Program Files\1Password\1Password.exe".into(),
    );

    // 1. Semantic UIA `press` with `real_input: true` MUST still be forbidden (no UIA bypass).
    let mut press_real = element_action_req(display_id, 1, "press");
    press_real.real_input = Some(true);
    let err = core
        .dispatch(6, "elementAction", &to_params(&press_real))
        .unwrap_err();
    assert_eq!(err.code, "forbidden");
    assert!(backend.state.lock().uia_actions.is_empty());

    // 2. Pointer `click` with `real_input: true` routes to Input Queue approval (`input_pending`).
    let mut click_real = element_action_req(display_id, 1, "click");
    click_real.real_input = Some(true);
    let pending = core
        .dispatch(6, "elementAction", &to_params(&click_real))
        .unwrap_err();
    assert_eq!(pending.code, "input_pending");

    // 3. Split mouseDown over foreground SendInput is rejected with `invalid`.
    backend
        .state
        .lock()
        .process_names
        .insert(SAMPLE_PID, r"C:\Program Files\Sample\sample.exe".into());
    let split_err = core
        .dispatch(
            6,
            "mouseDown",
            &to_params(&MouseButtonRequest {
                display_id,
                modifiers: vec![],
                real_input: true,
                x: Some(120.0),
                y: Some(120.0),
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap_err();
    assert_eq!(split_err.code, "invalid");
}

fn stale_reuse(change_title: bool) {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let display_id = create_default_display(&core, 1, "reuse")["displayId"]
        .as_i64()
        .unwrap();
    let read = || {
        core.dispatch(
            1,
            "windowState",
            &to_params(&WindowStateRequest {
                display_id,
                window_id: 9001,
                root: None,
                max_depth: None,
                image: Some(false),
            }),
        )
        .unwrap()
    };
    read();
    let mut edit = element_action_req(display_id, 3, "insert_text");
    edit.value = Some("draft".into());
    let type_text = || core.dispatch(1, "elementAction", &to_params(&edit));
    type_text().unwrap();
    type_text().unwrap();
    if change_title {
        backend.state.lock().windows[0].title = "Another chat".into();
    } else {
        core.dispatch(
            1,
            "key",
            &to_params(&KeyRequest {
                display_id,
                window_id: None,
                keys: "Return".into(),
                via_input_method: false,
                input_source: None,
                purpose: None,
                expect_seconds: None,
            }),
        )
        .unwrap();
    }
    let err = type_text().unwrap_err();
    assert_eq!(err.code, "stale_element");
    assert!(!err.message.contains("Notes") && !err.message.contains("Another chat"));
    assert_eq!(backend.state.lock().uia_actions.len(), 2);
    read();
    type_text().unwrap();
    let weak = Arc::downgrade(&backend);
    backend.state.lock().uia_find_hook = Some(Arc::new(move || {
        weak.upgrade().unwrap().state.lock().windows[0].title = "Changed during lookup".into();
    }));
    assert_eq!(type_text().unwrap_err().code, "stale_element");
    assert_eq!(backend.state.lock().uia_actions.len(), 3);
}

#[test]
fn stale_reuse_after_title_change() {
    stale_reuse(true);
}
#[test]
fn stale_reuse_after_return() {
    stale_reuse(false);
}

#[test]
fn a_press_the_agent_can_no_longer_release_is_let_go() {
    for end in [
        "takeover",
        "take back",
        "close",
        "disconnect",
        "second press",
    ] {
        let backend = SemanticMockBackend::with_primary_and_window();
        let core = WindowsCore::with_backend(backend.clone());
        let created = core
            .dispatch(
                2,
                "createDisplay",
                &to_params(&json!({"client": "codex", "sessionKey": "s", "title": "t", "width": 1920, "height": 1080, "new": false})),
            )
            .unwrap();
        let id = created["displayId"].as_u64().unwrap();
        backend.state.lock().windows[0].bounds = ScreenRect::new(40, 50, 900, 500);
        let give = core
            .transfer_candidates(id, Transfer::Give)
            .unwrap()
            .remove(0);
        core.transfer_window(id, Transfer::Give, &give).unwrap();
        let hwnd = give.hwnd;
        let display = core.registry.lock().displays[&id].bounds;
        let window = backend.state.lock().windows[0].bounds;
        let down = to_params(&json!({
            "displayId": id,
            "x": window.x - display.x + 100,
            "y": window.y - display.y + 100,
            "modifiers": [],
            "realInput": false,
        }));
        core.dispatch(2, "mouseDown", &down).unwrap();
        assert!(backend.state.lock().cancelled_presses.is_empty());
        match end {
            "takeover" => {
                core.set_takeover(id, true).unwrap();
            }
            "take back" => {
                let choice = core
                    .transfer_candidates(id, Transfer::TakeBack)
                    .unwrap()
                    .remove(0);
                core.transfer_window(id, Transfer::TakeBack, &choice)
                    .unwrap();
            }
            "close" => core.end_display_from_ui(id).unwrap(),
            "disconnect" => core.release_connection(2),
            _ => {
                core.dispatch(2, "mouseDown", &down).unwrap();
            }
        }
        core.settle_releases();
        assert_eq!(backend.state.lock().cancelled_presses, [hwnd], "{end}");
    }
}

pub(super) fn held_display(name: &str) -> (Arc<SemanticMockBackend>, Arc<WindowsCore>, u64, Value) {
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = WindowsCore::with_backend_and_watchdog(backend.clone(), Duration::from_secs(60));
    let id = create_default_display(&core, 9, name)["displayId"]
        .as_u64()
        .unwrap();
    let at = json!({
        "displayId": id, "x": 120.0, "y": 120.0, "button": "left", "count": 1,
        "deltaX": 0.0, "deltaY": -1.0, "modifiers": [], "realInput": false,
    });
    (backend, Arc::new(core), id, at)
}

#[test]
fn a_click_ends_the_press_before_it_and_a_scroll_over_another_window_keeps_it() {
    let (backend, core, id, at) = held_display("ended");
    let held = || core.registry.lock().displays[&id].pressed.is_some();
    for (method, after) in [("mouseDown", true), ("scroll", true), ("click", false)] {
        core.dispatch(9, method, &to_params(&at)).unwrap();
        assert_eq!(held(), after, "{method}");
        let mut state = backend.state.lock();
        let mut above = state.windows[0].clone();
        above.hwnd = 9002;
        state.windows.insert(0, above);
    }
    let state = backend.state.lock();
    assert_eq!(state.post_scrolls[0].0, 9002);
    assert_eq!(state.scrolls_held, [Some(9001)]);
}

#[test]
fn input_asks_about_the_app_that_owns_the_control_under_it() {
    let (backend, core, _, at) = held_display("embedded");
    let mut state = backend.state.lock();
    state.recipient = Some(4300);
    state
        .process_names
        .insert(4300, r"C:\Program Files\1Password\1Password.exe".into());
    drop(state);
    let err = core.dispatch(9, "click", &to_params(&at)).unwrap_err();
    assert_eq!(err.code, "forbidden", "{err}");
    assert!(backend.state.lock().post_clicks.is_empty());
}

#[test]
fn a_refused_release_ends_the_press() {
    for embedded in [true, false] {
        let (backend, core, id, at) = held_display("refused");
        core.dispatch(9, "mouseDown", &to_params(&at)).unwrap();
        {
            let mut state = backend.state.lock();
            let protected = if embedded { 4300 } else { state.windows[0].pid };
            state.recipient = Some(protected);
            let name = r"C:\Program Files\1Password\1Password.exe".into();
            state.process_names.insert(protected, name);
        }
        core.dispatch(9, "mouseUp", &to_params(&at)).unwrap_err();
        assert!(core.registry.lock().displays[&id].pressed.is_none());
        assert_eq!(backend.state.lock().cancelled_presses.len(), 1);
    }
}
