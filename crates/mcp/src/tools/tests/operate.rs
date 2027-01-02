//! `operate`: one call opens an app, runs steps and shows the window in
//! front, and the server keeps where the work happens.

use super::{args, call, methods, scripted, shot};
use crate::tools::Output;
use serde_json::{Value, json};

const FORM: &str = "[0] window \"Form\" at (640,400) 760×560\n  [1] textfield \"Name\" at (600,200) 200×24\n  [2] button \"Save\" at (700,300) 80×24\n  [3] row at (300,400) 100×40\n  [4] row at (300,440) 100×40";

fn state(window: i64, tree: &str) -> Value {
    let mut state = shot();
    state["window"] = json!({ "windowId": window, "title": "Form", "app": "Forms" });
    state["tree"] = json!(tree);
    state["elements"] = json!(5);
    state
}

fn windows(ids: &[i64]) -> Value {
    json!({ "windows": ids.iter().map(|id| json!({ "windowId": id })).collect::<Vec<_>>() })
}

fn opening() -> Vec<super::ScriptStep> {
    vec![
        (
            "createDisplay",
            Ok(json!({ "displayId": 3, "width": 1280, "height": 800, "scale": 1.0 })),
        ),
        ("placeWindow", Ok(json!({ "placed": true, "windowId": 5 }))),
        ("listWindows", Ok(windows(&[5]))),
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Ok(state(5, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]
}

fn said(output: &Output) -> String {
    let Output::Content(content) = output else {
        panic!("operate answers with content");
    };
    let texts = content.iter().filter_map(|part| part["text"].as_str());
    texts.collect::<Vec<_>>().join("\n")
}

const OPEN: &str = "work in my open form";

#[tokio::test]
async fn it_takes_the_window_the_user_named_and_shows_it() {
    let (control, calls) = scripted(opening());
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    let output = call("operate", &open, &control).await.unwrap();
    let said = said(&output);
    assert!(
        said.starts_with("Window 5 \"Form\" of \"Forms\"."),
        "{said}"
    );
    assert!(said.contains("[2] button \"Save\""), "{said}");
    assert_eq!(calls.lock()[1].1["userInstruction"], OPEN);
}

#[tokio::test]
async fn steps_go_on_in_the_same_window_until_another_comes_up() {
    let mut script = opening();
    script.extend([
        ("elementAction", Ok(json!({}))),
        ("listWindows", Ok(windows(&[5]))),
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("listWindows", Ok(windows(&[9, 5]))),
        ("listWindows", Ok(windows(&[9, 5]))),
        (
            "windowState",
            Ok(state(9, "[0] sheet \"Sure?\" at (640,400) 200×100")),
        ),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, calls) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [
        { "do": "set", "element": 1, "text": "Ada" },
        { "do": "click", "element": 2 },
        { "do": "click", "element": 3 },
    ] }));
    let said = said(&call("operate", &steps, &control).await.unwrap());
    assert!(said.contains("Steps 1 to 2 ran"), "{said}");
    assert!(said.contains("another window came up"), "{said}");
    assert!(said.contains("Window 9"), "{said}");
    let actions: Vec<Value> = calls
        .lock()
        .iter()
        .filter(|(method, _)| method == "elementAction")
        .map(|(_, params)| json!([params["element"], params["action"], params["value"]]))
        .collect();
    assert_eq!(
        actions,
        [json!([1, "set_value", "Ada"]), json!([2, "press", null])]
    );
}

#[tokio::test]
async fn steps_go_on_when_their_own_window_comes_to_the_front() {
    let mut script = opening();
    script.extend([
        (
            "listWindows",
            Ok(json!({ "displayId": 3, "windowId": 9, "frontWindowId": 5 })),
        ),
        ("elementAction", Ok(json!({}))),
        ("listWindows", Ok(windows(&[9, 5]))),
        ("elementAction", Ok(json!({}))),
        ("listWindows", Ok(windows(&[5, 9]))),
        ("listWindows", Ok(windows(&[5, 9]))),
        ("windowState", Ok(state(5, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, calls) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "window": 9, "steps": [
        { "do": "set", "element": 1, "text": "Ada" },
        { "do": "set", "element": 2, "text": "Lovelace" },
        { "do": "set", "element": 3, "text": "London" },
    ] }));
    let said = said(&call("operate", &steps, &control).await.unwrap());
    let edits = methods(&calls);
    assert_eq!(edits.iter().filter(|m| *m == "elementAction").count(), 2);
    assert!(said.contains("Steps 1 to 2 ran"), "{said}");
    assert!(said.contains("another window came up"), "{said}");
}

#[tokio::test]
async fn a_failed_step_still_shows_the_window() {
    let mut script = opening();
    script.extend([
        ("elementAction", Err("no element 99")),
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Ok(state(5, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, _) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [{ "do": "click", "element": 99 }] }));
    let said = said(&call("operate", &steps, &control).await.unwrap());
    assert!(
        said.contains("Step 1 (click) failed: no element 99"),
        "{said}"
    );
    assert!(said.contains("[2] button \"Save\""), "{said}");
}

#[tokio::test]
async fn a_drag_follows_the_rows_that_a_step_before_moved() {
    let mut script = opening();
    script.extend([
        ("scroll", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("listWindows", Ok(windows(&[5]))),
        ("elementAction", Ok(json!({ "at": [300, 320, 100, 40] }))),
        ("elementAction", Err("the row is out of view")),
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Ok(state(5, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, calls) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [
        { "do": "scroll", "at": [300, 400], "direction": "down", "amount": 2 },
        { "do": "drag", "element": 3, "to_element": 4 },
    ] }));
    let said = said(&call("operate", &steps, &control).await.unwrap());
    assert!(said.contains("Step 1 ran"), "{said}");
    assert!(said.contains("the row is out of view"), "{said}");
    assert!(!methods(&calls).contains(&"drag".to_string()));
}

#[tokio::test]
async fn a_row_drops_between_two_others() {
    let mut script = opening();
    script.extend([
        ("elementAction", Ok(json!({ "at": [300, 360, 100, 40] }))),
        ("elementAction", Ok(json!({ "at": [300, 440, 100, 40] }))),
        ("drag", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Ok(state(5, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, calls) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [
        { "do": "drag", "element": 3, "to_element": 4, "place": "after" },
    ] }));
    call("operate", &steps, &control).await.unwrap();
    let calls = calls.lock();
    let (_, drag) = calls.iter().find(|(method, _)| method == "drag").unwrap();
    assert_eq!(
        [&drag["fromX"], &drag["fromY"], &drag["toX"], &drag["toY"]],
        [300.0, 360.0, 300.0, 459.0]
    );
}

#[tokio::test]
async fn a_hover_goes_to_the_elements_center() {
    let mut script = opening();
    script.extend([
        ("elementAction", Ok(json!({ "at": [300, 360, 100, 40] }))),
        ("move", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Ok(state(5, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, calls) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [{ "do": "hover", "element": 3 }] }));
    call("operate", &steps, &control).await.unwrap();
    let calls = calls.lock();
    let (_, moved) = calls.iter().find(|(method, _)| method == "move").unwrap();
    assert_eq!([&moved["x"], &moved["y"]], [300.0, 360.0]);
}

#[tokio::test]
async fn an_ended_display_asks_for_the_app_again() {
    let mut script = opening();
    script.push(("listWindows", Err("ended|display 3 has ended")));
    let (control, _) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    for expected in ["when you give app", "no window open yet"] {
        let Err(error) = call("operate", &args(json!({})), &control).await else {
            panic!("the display ended");
        };
        assert!(error.message.contains(expected), "{}", error.message);
    }
}

#[tokio::test]
async fn steps_without_an_app_need_a_window_first() {
    let (control, calls) = scripted(vec![]);
    let Err(error) = call("operate", &args(json!({})), &control).await else {
        panic!("nothing is open yet");
    };
    assert!(error.message.contains("give app"));
    assert_eq!(methods(&calls), Vec::<String>::new());
}

#[tokio::test]
async fn an_app_with_no_window_runs_no_step_in_another_apps() {
    let mut script = opening();
    script.extend([
        ("listWindows", Ok(json!({}))),
        opening().remove(0),
        (
            "launchApp",
            Ok(json!({ "note": "Notes is still starting." })),
        ),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, calls) = scripted(script);
    let forms = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &forms, &control).await.unwrap();
    let notes = args(json!({ "app": "Notes", "steps": [{ "do": "click", "element": 2 }] }));
    let Err(error) = call("operate", &notes, &control).await else {
        panic!("Notes shows no window");
    };
    assert!(
        error.message.contains("Notes shows no window yet"),
        "{}",
        error.message
    );
    assert!(!methods(&calls).contains(&"elementAction".to_string()));
    let ends = methods(&calls)
        .iter()
        .filter(|m| *m == "finishDisplay")
        .count();
    assert_eq!(ends, 2, "one for each call");
}

#[tokio::test]
async fn a_refused_drop_stops_before_the_next_step() {
    let mut script = opening();
    script.extend([
        ("elementAction", Ok(json!({ "at": [300, 400, 100, 40] }))),
        ("elementAction", Ok(json!({ "at": [300, 440, 100, 40] }))),
        ("drag", Err("Nothing took the drop")),
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Ok(state(5, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, calls) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [
        { "do": "drag", "element": 3, "to_element": 4 },
        { "do": "click", "element": 2 },
    ] }));
    let said = said(&call("operate", &steps, &control).await.unwrap());
    assert!(said.contains("Step 1 (drag) failed"), "{said}");
    let calls = calls.lock();
    assert!(calls.iter().all(|(_, params)| params["action"] != "press"));
}

#[tokio::test]
async fn a_closed_menu_lists_its_items_to_press_next() {
    let mut script = opening();
    script.extend([
        (
            "elementAction",
            Ok(json!({ "menu": "[7] menuitem \"Archive\"" })),
        ),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, _) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [{ "do": "click", "element": 2 }] }));
    let said = said(&call("operate", &steps, &control).await.unwrap());
    assert!(said.contains("[7] menuitem \"Archive\""), "{said}");
}

#[tokio::test]
async fn keys_go_to_the_window_the_call_names() {
    let mut script = opening();
    script.extend([
        has(3, 9),
        ("key", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("listWindows", Ok(windows(&[5, 9]))),
        ("windowState", Ok(state(9, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, calls) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "window": 9, "steps": [{ "do": "key", "text": "cmd+s" }] }));
    call("operate", &steps, &control).await.unwrap();
    let calls = calls.lock();
    let (_, key) = calls.iter().find(|(method, _)| method == "key").unwrap();
    assert_eq!(key["windowId"], 9);
}

fn has(display: i64, window: i64) -> super::ScriptStep {
    let found = json!({ "displayId": display, "windowId": window, "frontWindowId": window });
    ("listWindows", Ok(found))
}

#[tokio::test]
async fn a_window_the_session_has_goes_on_there_on_any_display() {
    for (named, asked) in [
        (json!({ "app": "Notes" }), json!({ "ownWindowOf": "Notes" })),
        (json!({ "window": 9 }), json!({ "ownWindow": 9 })),
        (
            json!({ "app": "Notes", "window": 9 }),
            json!({ "ownWindow": 9 }),
        ),
    ] {
        let mut script = opening();
        script.extend([
            has(2, 9),
            ("elementAction", Ok(json!({}))),
            ("settle", Ok(json!({}))),
            ("listWindows", Ok(windows(&[9]))),
            ("windowState", Ok(state(9, FORM))),
            ("finishDisplay", Ok(json!({}))),
        ]);
        let (control, calls) = scripted(script);
        let forms = args(json!({ "app": "Forms", "user_instruction": OPEN }));
        call("operate", &forms, &control).await.unwrap();
        let before = calls.lock().len();
        let mut press = args(named);
        press.insert("steps".into(), json!([{ "do": "click", "element": 2 }]));
        call("operate", &press, &control).await.unwrap();
        let calls = calls.lock();
        let (_, mut look) = calls[before].clone();
        look.as_object_mut().unwrap().remove("sessionKey");
        let mut expected = asked;
        expected["firstDisplay"] = json!(3);
        assert_eq!(look, expected);
        let (_, press) = calls.iter().find(|(m, _)| m == "elementAction").unwrap();
        assert_eq!([&press["displayId"], &press["windowId"]], [2, 9]);
    }
}

#[tokio::test]
async fn a_window_the_session_does_not_have_touches_no_display() {
    let (control, calls) = scripted(vec![("listWindows", Ok(json!({})))]);
    let Err(error) = call("operate", &args(json!({ "window": 9 })), &control).await else {
        panic!("the session has no such window");
    };
    assert!(error.message.contains("window 9"), "{}", error.message);
    assert_eq!(methods(&calls), ["listWindows"]);
}

#[tokio::test]
async fn a_new_display_with_an_ended_ones_number_is_not_the_one_worked_on() {
    for (reused, ends) in [(true, 2), (false, 1)] {
        let made =
            json!({ "displayId": 3, "width": 1280, "height": 800, "scale": 1.0, "reused": reused });
        let again =
            json!({ "displayId": 3, "width": 1280, "height": 800, "scale": 1.0, "reused": true });
        let mut script = opening();
        script.extend([
            ("createDisplay", Ok(made)),
            ("listWindows", Ok(json!({}))),
            ("createDisplay", Ok(again)),
            ("launchApp", Err("it did not start")),
            ("finishDisplay", Ok(json!({}))),
        ]);
        let (control, calls) = scripted(script);
        let forms = args(json!({ "app": "Forms", "user_instruction": OPEN }));
        call("operate", &forms, &control).await.unwrap();
        call("create_display", &args(json!({})), &control)
            .await
            .unwrap();
        let notes = args(json!({ "app": "Notes" }));
        assert!(call("operate", &notes, &control).await.is_err());
        let ended = methods(&calls);
        let ended = ended.iter().filter(|m| *m == "finishDisplay").count();
        assert_eq!(ended, ends, "reused: {reused}");
    }
}

#[tokio::test]
async fn a_window_on_the_users_screen_is_asked_for_through_operate() {
    let (control, _) = scripted(vec![
        ("listWindows", Ok(json!({}))),
        opening().remove(0),
        (
            "launchApp",
            Ok(json!({ "wasRunning": true, "reason": "no_new_window" })),
        ),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let Err(error) = call("operate", &args(json!({ "app": "Forms" })), &control).await else {
        panic!("the window is the user's");
    };
    let said = error.message;
    assert!(said.contains("call operate again"), "{said}");
    assert!(said.contains("If the user told you in this chat"), "{said}");
}

#[tokio::test]
async fn an_app_that_fails_to_open_ends_the_display_made_for_it() {
    let (control, calls) = scripted(
        opening()
            .into_iter()
            .chain([
                ("listWindows", Ok(json!({}))),
                (
                    "createDisplay",
                    Ok(json!({ "displayId": 4, "width": 1280, "height": 800, "scale": 1.0 })),
                ),
                ("launchApp", Err("no app named Nots")),
                ("finishDisplay", Ok(json!({}))),
            ])
            .collect(),
    );
    let forms = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &forms, &control).await.unwrap();
    assert!(
        call("operate", &args(json!({ "app": "Nots" })), &control)
            .await
            .is_err()
    );
    let calls = calls.lock();
    let ended: Vec<&Value> = calls
        .iter()
        .filter(|(method, _)| method == "finishDisplay")
        .map(|(_, params)| &params["displayId"])
        .collect();
    assert_eq!(ended, [3, 4]);
}

#[tokio::test]
async fn closing_the_last_window_says_so_and_forgets_it() {
    let mut script = opening();
    script.extend([
        ("key", Ok(json!({ "note": "Went in through a menu." }))),
        ("settle", Ok(json!({}))),
        ("listWindows", Ok(windows(&[]))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, _) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let close = args(json!({ "steps": [{ "do": "key", "text": "cmd+w" }] }));
    let said = said(&call("operate", &close, &control).await.unwrap());
    assert!(said.contains("Went in through a menu."), "{said}");
    assert!(said.contains("Step 1 ran"), "{said}");
    assert!(said.contains("No window is open"), "{said}");
    let Err(error) = call("operate", &args(json!({})), &control).await else {
        panic!("nothing is open any more");
    };
    assert!(error.message.contains("give app"), "{}", error.message);
}

#[tokio::test]
async fn a_last_look_that_fails_still_says_which_steps_ran() {
    let mut script = opening();
    script.extend([
        ("key", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Err("the app didn't answer")),
        ("finishDisplay", Ok(json!({}))),
    ]);
    let (control, _) = scripted(script);
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let save = args(json!({ "steps": [{ "do": "key", "text": "cmd+s" }] }));
    let Err(error) = call("operate", &save, &control).await else {
        panic!("the read failed");
    };
    assert!(
        error
            .message
            .starts_with("Step 1 ran; don't repeat it.\nthe app"),
        "{}",
        error.message
    );
}

fn operated(steps: Vec<super::ScriptStep>) -> Vec<super::ScriptStep> {
    let mut script = opening();
    script.extend(steps);
    script.extend([
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Ok(state(5, FORM))),
        ("finishDisplay", Ok(json!({}))),
    ]);
    script
}

#[tokio::test]
async fn a_name_reaches_what_a_step_before_brought_up() {
    let (control, calls) = scripted(operated(vec![
        ("elementAction", Ok(json!({ "at": [300, 400, 100, 40] }))),
        ("move", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("listWindows", Ok(windows(&[5]))),
        ("windowState", Ok(json!({ "element": 7 }))),
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
    ]));
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [
        { "do": "hover", "element": 3 },
        { "do": "click", "name": "Export" },
    ] }));
    call("operate", &steps, &control).await.unwrap();
    let pressed = calls.lock().iter().any(|(method, p)| {
        method == "elementAction" && p["element"] == 7 && p["action"] == "press"
    });
    assert!(pressed);
}

#[tokio::test]
async fn a_drag_by_name_asks_for_rows() {
    let at = |y: i64| Ok(json!({ "at": [300, y, 100, 40] }));
    let (control, calls) = scripted(operated(vec![
        ("windowState", Ok(json!({ "element": 7 }))),
        ("windowState", Ok(json!({ "element": 8 }))),
        ("elementAction", at(400)),
        ("elementAction", at(500)),
        ("drag", Ok(json!({}))),
        ("settle", Ok(json!({}))),
    ]));
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let steps = args(json!({ "steps": [{ "do": "drag", "name": "Lunch", "to_name": "Dinner" }] }));
    call("operate", &steps, &control).await.unwrap();
    let calls = calls.lock();
    let asked: Vec<_> = calls
        .iter()
        .filter(|(method, p)| method == "windowState" && !p["find"].is_null())
        .map(|(_, p)| (p["find"].clone(), p["row"].clone()))
        .collect();
    assert_eq!(
        asked,
        [
            (json!("Lunch"), json!(true)),
            (json!("Dinner"), json!(true))
        ]
    );
}

#[tokio::test]
async fn a_name_the_host_does_not_find_stops_before_the_step() {
    let whole_tree = Ok(state(5, FORM));
    for (reply, why) in [
        (Err("2 elements are named \"Save\""), "2 elements are named"),
        (whole_tree, "names don't work on this display"),
    ] {
        let (control, calls) = scripted(operated(vec![("windowState", reply)]));
        let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
        call("operate", &open, &control).await.unwrap();
        let steps = args(json!({ "steps": [{ "do": "click", "name": "Save" }] }));
        let said = said(&call("operate", &steps, &control).await.unwrap());
        assert!(said.contains(why), "{said}");
        assert!(!methods(&calls).contains(&"elementAction".to_string()));
    }
}

#[tokio::test]
async fn a_name_a_step_has_no_use_for_stops_before_it() {
    for (step, why) in [
        (
            json!({ "do": "key", "name": "Search", "text": "Return" }),
            "takes no name",
        ),
        (
            json!({ "do": "key", "to_name": "Search", "text": "Return" }),
            "only drag takes to_name",
        ),
        (json!({ "do": "wait", "name": "Search" }), "takes no name"),
    ] {
        let (control, calls) = scripted(operated(vec![]));
        let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
        call("operate", &open, &control).await.unwrap();
        let steps = args(json!({ "steps": [step] }));
        let said = said(&call("operate", &steps, &control).await.unwrap());
        assert!(said.contains(why), "{said}");
        assert!(!methods(&calls).contains(&"key".to_string()));
    }
}

#[tokio::test]
async fn something_to_open_needs_its_app_and_runs_no_step_elsewhere() {
    let (control, calls) = scripted(operated(vec![]));
    let open = args(json!({ "app": "Forms", "user_instruction": OPEN }));
    call("operate", &open, &control).await.unwrap();
    let before = methods(&calls).len();
    let bare = args(json!({
        "window": 5, "open": "/tmp/a.txt", "steps": [{ "do": "key", "text": "Return" }]
    }));
    let refused = call("operate", &bare, &control)
        .await
        .err()
        .expect("open needs app");
    assert!(refused.message.contains("give app"), "{}", refused.message);
    assert_eq!(methods(&calls).len(), before);
}
