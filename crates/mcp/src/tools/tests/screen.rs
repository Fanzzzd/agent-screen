use super::{args as object, scripted, shot};
use crate::control::{Control, ControlError, Object};
use crate::session::Session;
use crate::tools::args::{decode, duration};
use crate::tools::computer::computer;
use crate::tools::displays::use_display;
use crate::tools::elements::{WindowState, act_on_element, closed_window_text, wait_output};
use crate::tools::schema::computer::ComputerParams;
use crate::tools::schema::elements::GetWindowStateParams;
use crate::tools::{Output, run, text, with_turns};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

#[test]
fn every_element_action_has_a_user_display_classification() {
    let tools = crate::tools::definitions();
    let tool = tools
        .iter()
        .find(|t| t["name"] == "act_on_element")
        .unwrap();
    let actions = tool["inputSchema"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    assert!(!actions.is_empty());
    for action in actions {
        let action = action.as_str().unwrap();
        assert!(
            agent_screen_model::direct_input::classify_element_action(action).is_some(),
            "unclassified act_on_element action {action}"
        );
    }
}

#[test]
fn durations_past_their_limit_fail_with_it() {
    let error = duration(Some(45.0), "wait", 30.0).unwrap_err();
    assert!(
        error.message.contains("0 to 30 seconds"),
        "{}",
        error.message
    );
    assert!(
        error.message.contains("call wait again"),
        "{}",
        error.message
    );
    assert!(duration(Some(12.0), "hold_key", 10.0).is_err());
    assert!((duration(Some(2.5), "wait", 30.0).unwrap() - 2.5).abs() < f64::EPSILON);
    assert!((duration(None, "wait", 30.0).unwrap() - 1.0).abs() < f64::EPSILON);
}

fn state(before: Option<&str>, tree: &str) -> WindowState {
    use agent_screen_model::tree::TreeSnapshot;
    WindowState {
        window: 7,
        root: None,
        depth_limited: false,
        header: "Window 7: {} 3 elements.".into(),
        strayed: String::new(),
        snapshot: TreeSnapshot::complete(tree),
        before: before.map(TreeSnapshot::complete),
        image: Some(json!({ "type": "image", "data": "AAAA" })),
        app_note: None,
    }
}

fn first_text(content: &[Value]) -> &str {
    content[0]["text"].as_str().unwrap()
}

#[test]
fn a_tree_the_app_cut_keeps_its_marks() {
    let tree = "[0] group \"List\"\n  … more inside: 800 children not read\n[1] group \"Pane\"\n  … more inside: 1 child not read";
    let mut cut = state(None, tree);
    cut.depth_limited = true;
    let content = cut.content(Some(0));
    let text = first_text(&content).to_string();
    assert!(text.ends_with(tree), "{text}");
    assert!(text.contains("Deeper elements were not read"), "{text}");
    assert_eq!(content[1]["type"], "image");
}

#[test]
fn act_on_element_changes_list_only_what_moved() {
    let before = "[0] button \"Send\"\n[1] textfield value=\"hi\"";
    let after = "[0] button \"Send\" disabled\n[1] textfield value=\"hi\"";
    let changed = state(Some(before), after).changes(None);
    let text = first_text(&changed);
    assert!(text.ends_with("~ [0] button \"Send\" disabled"), "{text}");
    assert!(!text.contains("textfield"), "{text}");
    assert!(first_text(&state(Some(after), after).changes(None)).contains("didn't change"));
    // No tree before: the whole state.
    assert!(first_text(&state(None, after).changes(None)).ends_with(after));

    // A truncated snapshot after a complete baseline never emits `-` deletions.
    let mut partial = state(Some(before), "[0] button \"Send\" disabled");
    partial.snapshot = agent_screen_model::tree::TreeSnapshot::truncated(
        "[0] button \"Send\" disabled",
        agent_screen_model::tree::TruncationReasons::NODE_CAP,
    );
    let partial_out = partial.changes(None);
    let partial_text = first_text(&partial_out);
    assert!(
        partial_text.contains("~ [0] button \"Send\" disabled"),
        "{partial_text}"
    );
    assert!(!partial_text.contains("- [1]"), "{partial_text}");
    assert!(partial_text.contains("element budget"), "{partial_text}");

    let mut partial_same = state(Some(before), "[0] button \"Send\"");
    partial_same.snapshot = agent_screen_model::tree::TreeSnapshot::truncated(
        "[0] button \"Send\"",
        agent_screen_model::tree::TruncationReasons::PARTIAL_READ,
    );
    let same_out = partial_same.changes(None);
    let same_text = first_text(&same_out);
    assert!(same_text.contains("No visited elements"), "{same_text}");
    assert!(same_text.contains("partial read error"), "{same_text}");
    assert!(!same_text.contains("- [1]"), "{same_text}");
}

#[test]
fn wait_output_names_what_fired_and_lists_changes() {
    let reply = |v: Value| v.as_object().unwrap().clone();
    let fired = wait_output(
        3,
        5,
        None,
        &reply(json!({
            "outcome": "fired", "fired": ["appeared", "disappeared"],
            "matched": ["[9] statictext value=\"Delivered\"", "[7] statictext value=\"Sending\""],
            "changes": "+ [9] statictext value=\"Delivered\"\n- [7] statictext value=\"Sending\"",
            "baselineFromAgent": true, "waitedSeconds": 1.6
        })),
    );
    assert!(
        fired.starts_with("appeared and disappeared after 1.6 s in window 5."),
        "{fired}"
    );
    assert!(fired.contains("since its last tree you got"), "{fired}");
    assert!(
        fired.ends_with(
            "\n\n+ [9] statictext value=\"Delivered\"\n- [7] statictext value=\"Sending\""
        ),
        "{fired}"
    );
    assert!(!fired.contains("operating"), "{fired}");
    let mine = wait_output(
        3,
        5,
        Some(4),
        &reply(
            json!({ "outcome": "fired", "fired": ["changed"], "changes": "~ [6] row", "takeover": true, "waitedSeconds": 0.5 }),
        ),
    );
    assert!(
        mine.starts_with("changed after 0.5 s in window 5, subtree [4]."),
        "{mine}"
    );
    assert!(
        mine.contains("since the call started") && mine.contains("may be theirs"),
        "{mine}"
    );
}

#[test]
fn wait_output_summarizes_a_timeout_and_says_why_nothing_could_fire() {
    let reply = |v: Value| v.as_object().unwrap().clone();
    let quiet = wait_output(
        3,
        5,
        None,
        &reply(
            json!({ "outcome": "timedOut", "elements": 12, "baselineFromAgent": false, "waitedSeconds": 2.0 }),
        ),
    );
    assert!(
        !quiet.contains("budget") && !quiet.contains("max_depth"),
        "{quiet}"
    );
    let cut = wait_output(
        3,
        5,
        None,
        &reply(
            json!({ "outcome": "fired", "fired": ["appeared"], "changes": "+ [500] row", "truncated": true, "depthLimited": true }),
        ),
    );
    assert!(
        cut.contains("budget of 400 elements") && cut.contains("pass root"),
        "{cut}"
    );
    assert!(cut.contains("deeper than max_depth"), "{cut}");
    let partial_wait = wait_output(
        3,
        5,
        None,
        &reply(json!({
            "outcome": "timedOut",
            "elements": 20,
            "truncated": true,
            "truncationReasons": ["time_budget", "partial_read"]
        })),
    );
    assert!(
        partial_wait.contains("time budget, partial read error"),
        "{partial_wait}"
    );
    assert!(
        quiet.starts_with("timed_out after 2 s in window 5: no condition fired."),
        "{quiet}"
    );
    assert!(
        quiet.contains("12 elements") && quiet.ends_with("Nothing changed since the call started."),
        "{quiet}"
    );
    let many = (0..30)
        .map(|n| format!("~ [{n}] row"))
        .collect::<Vec<_>>()
        .join("\n");
    let busy = wait_output(
        3,
        5,
        None,
        &reply(
            json!({ "outcome": "timedOut", "elements": 40, "changes": many, "disappearsAbsent": true, "waitedSeconds": 30.0 }),
        ),
    );
    assert!(
        busy.contains("matched no condition") && busy.ends_with("… and 10 more"),
        "{busy}"
    );
    assert!(busy.contains("nothing could disappear"), "{busy}");
    let silent = wait_output(
        3,
        5,
        None,
        &reply(json!({ "outcome": "timedOut", "elements": null, "unanswered": 4 })),
    );
    assert!(silent.contains("answered no read"), "{silent}");
    for (outcome, start) in [
        (json!({ "outcome": "windowClosed" }), "window_closed"),
        (json!({ "outcome": "windowLeft" }), "window_left"),
        (
            json!({ "outcome": "windowOnOtherSpace" }),
            "window_on_other_space",
        ),
        (json!({ "outcome": "windowMinimized" }), "window_minimized"),
        (json!({ "outcome": "windowHidden" }), "window_hidden"),
        (json!({ "outcome": "rootGone" }), "root_gone"),
        (json!({ "outcome": "displayEnded" }), "display_ended"),
    ] {
        assert!(wait_output(3, 5, None, &reply(outcome)).starts_with(start));
    }
    // An app that says why: the agent reads its words.
    let why = wait_output(
        3,
        5,
        None,
        &reply(json!({
            "outcome": "displayEnded",
            "endedReason": "end_display",
            "endedMessage": "display 3 has ended: this session ended it with end_display. Call create_display for a new one",
        })),
    );
    assert!(
        why.starts_with("display_ended after 0 s: display 3 has ended: this session ended it"),
        "{why}"
    );
    // A window out of sight is never called closed, and the agent is
    // told how place_window brings it back (#413).
    let space = wait_output(
        3,
        5,
        None,
        &reply(json!({ "outcome": "windowOnOtherSpace" })),
    );
    assert!(
        space.contains("still open") && space.contains("doesn't switch Spaces"),
        "{space}"
    );
    assert!(!space.contains("closed"), "{space}");
    let hidden = wait_output(3, 5, None, &reply(json!({ "outcome": "windowHidden" })));
    assert!(hidden.contains("place_window with window_id"), "{hidden}");
    assert!(!hidden.contains("Ask the user"), "{hidden}");
}

#[test]
fn a_closed_window_answer_names_the_window() {
    let list = json!({ "windows": [] });
    let text = closed_window_text(5, list.as_object().unwrap(), json!({}).as_object().unwrap());
    assert!(text.contains("closed window 5"), "{text}");
}

#[test]
fn turns_ride_on_every_kind_of_answer_once() {
    let mut turns = crate::control::Turns::default();
    turns.add(
        &[json!({ "w": 1, "app": "WeCom", "st": "use", "ev": "got", "why": "free" })],
        Some("It changed while away: look before you act."),
    );
    // A later reply in the same call restates the state without `ev`.
    turns.add(&[json!({ "w": 1, "app": "WeCom", "st": "use" })], None);
    assert_eq!(turns.entries[0]["ev"], "got");
    let object = with_turns(Ok(Output::Object(json!({ "placed": true }))), &turns);
    let Ok(Output::Object(object)) = object else {
        panic!("object")
    };
    assert_eq!(object["turns"][0]["why"], "free");
    assert!(
        object["note"]
            .as_str()
            .unwrap()
            .contains("look before you act")
    );
    let content = with_turns(Ok(Output::Content(vec![text("Clicked.")])), &turns);
    let Ok(Output::Content(content)) = content else {
        panic!("content")
    };
    let line = content[0]["text"].as_str().unwrap();
    assert!(line.starts_with("Clicked.\nturns: [{"), "{line}");
    let Err(error) = with_turns(Err(ControlError::new("away", "window 1 is away")), &turns) else {
        panic!("error")
    };
    assert!(error.message.contains("\nturns: ["));
    let none = with_turns(
        Ok(Output::Object(json!({}))),
        &crate::control::Turns::default(),
    );
    assert!(matches!(none, Ok(Output::Object(o)) if o.get("turns").is_none()));
}

#[test]
fn argument_errors_name_the_field_path() {
    let bad_display = object(json!({ "display_id": "one", "action": "screenshot" }));
    let err = decode::<ComputerParams>(&bad_display)
        .err()
        .expect("bad display_id");
    assert!(err.message.contains("display_id"), "{}", err.message);

    let bad_coord =
        object(json!({ "display_id": 1, "action": "left_click", "coordinate": [1, "x"] }));
    let err = decode::<ComputerParams>(&bad_coord)
        .err()
        .expect("bad coordinate");
    assert!(err.message.contains("coordinate[1]"), "{}", err.message);

    for (field, args) in [
        (
            "purpose",
            json!({ "display_id": 1, "action": "screenshot", "purpose": 1 }),
        ),
        (
            "in_seconds",
            json!({ "display_id": 1, "action": "screenshot", "in_seconds": "x" }),
        ),
        (
            "turn",
            json!({ "display_id": 1, "action": "screenshot", "turn": "bad" }),
        ),
        (
            "at_step_end",
            json!({ "display_id": 1, "action": "screenshot", "at_step_end": 1 }),
        ),
    ] {
        let err = decode::<ComputerParams>(&object(args)).err().expect(field);
        assert!(err.message.contains(field), "{field}: {}", err.message);
    }

    for (field, args) in [
        (
            "root",
            json!({ "display_id": 1, "window_id": 2, "root": "x" }),
        ),
        (
            "max_depth",
            json!({ "display_id": 1, "window_id": 2, "max_depth": "bad" }),
        ),
        (
            "purpose",
            json!({ "display_id": 1, "window_id": 2, "purpose": 1 }),
        ),
    ] {
        let err = decode::<GetWindowStateParams>(&object(args))
            .err()
            .expect(field);
        assert!(err.message.contains(field), "{field}: {}", err.message);
    }

    let bad_call = object(json!({
        "title": "t",
        "expected": "e",
        "actual": "a",
        "calls": [{ "tool": 42 }]
    }));
    let err = decode::<crate::tools::ReportIssueParams>(&bad_call)
        .err()
        .expect("bad call tool");
    assert!(err.message.contains("calls[0].tool"), "{}", err.message);

    let missing_window = object(json!({ "display_id": 1 }));
    let err = decode::<GetWindowStateParams>(&missing_window)
        .err()
        .expect("missing window_id");
    assert!(err.message.contains("window_id"), "{}", err.message);
}

fn click_args(extra: Value) -> Object {
    let mut args =
        object(json!({ "display_id": 7, "action": "left_click", "coordinate": [10, 10] }));
    if let Value::Object(extra) = extra {
        args.extend(extra);
    }
    args
}

fn only_text(content: &[Value]) -> String {
    content[0]["text"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn mouse_move_on_empty_space_keeps_the_strayed_window_hint() {
    let note = "No window received a move event at that point.";
    let (control, _) = scripted(vec![
        ("move", Ok(json!({ "note": note }))),
        (
            "screenshot",
            Ok(json!({ "strayed": [{ "app": "TextEdit", "windowId": 12 }] })),
        ),
    ]);
    let args = click_args(json!({ "action": "mouse_move" }));
    let out = computer(
        decode(&args).unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let said = only_text(&out);
    assert!(said.contains(note), "{said}");
    assert!(said.contains("call place_window with that id"), "{said}");
    assert!(!said.contains("Input route:"), "{said}");
}

/// as-ee5: the click ran, so a failed screenshot afterwards is not an
/// error the agent would answer by clicking again.
#[tokio::test]
async fn a_click_whose_screenshot_fails_reports_that_it_ran() {
    let (control, _) = scripted(vec![
        ("click", Ok(json!({ "route": "background" }))),
        ("screenshot", Err("display 7 ended")),
    ]);
    let out = computer(
        decode(&click_args(json!({}))).unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let said = only_text(&out);
    assert!(said.contains("action ran"), "{said}");
    assert!(
        said.contains("screenshot failed: display 7 ended"),
        "{said}"
    );
    assert!(said.contains("Input route: background"), "{said}");
}

#[tokio::test]
async fn a_click_whose_settle_fails_reports_that_it_ran() {
    let (control, _) = scripted(vec![
        ("click", Ok(json!({}))),
        ("settle", Err("display 7 ended")),
    ]);
    let args = click_args(json!({ "screenshot": false }));
    let out = computer(
        decode(&args).unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let said = only_text(&out);
    assert!(said.contains("action ran"), "{said}");
    assert!(said.contains("settle failed: display 7 ended"), "{said}");
}

#[tokio::test]
async fn a_bad_screenshot_argument_fails_before_the_click() {
    let (control, called) = scripted(vec![("click", Ok(json!({})))]);
    let args = click_args(json!({ "screenshot": "yes" }));
    assert!(
        run(
            "computer",
            &args,
            &Session {
                key: "k".into(),
                client: "test".into(),
                folder: "proj".into(),
            },
            &control,
            CancellationToken::new(),
        )
        .await
        .is_err()
    );
    assert!(called.lock().is_empty());
}

#[tokio::test]
async fn a_failed_screenshot_action_is_still_an_error() {
    let (control, _) = scripted(vec![("screenshot", Err("capture failed"))]);
    let args = object(json!({ "display_id": 7, "action": "screenshot" }));
    let error = computer(
        decode(&args).unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(
        error.message.contains("capture failed"),
        "{}",
        error.message
    );
}

fn press_args() -> Object {
    object(json!({ "display_id": 7, "window_id": 3, "element": 5, "action": "press" }))
}

fn content_text(output: Output) -> String {
    let Output::Content(content) = output else {
        panic!("not content");
    };
    content
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn an_element_action_whose_settle_fails_reports_that_it_ran() {
    let (control, _) = scripted(vec![
        ("elementAction", Ok(json!({ "note": "pressed it" }))),
        ("settle", Err("display 7 ended")),
    ]);
    let out = act_on_element(
        decode(&press_args()).unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let said = content_text(out);
    assert!(said.contains("pressed it"), "{said}");
    assert!(said.contains("action ran"), "{said}");
    assert!(said.contains("display 7 ended"), "{said}");
}

#[tokio::test]
async fn an_element_action_whose_state_read_fails_reports_that_it_ran() {
    let (control, _) = scripted(vec![
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("windowState", Err("capture_failed|capture failed")),
    ]);
    let out = act_on_element(
        decode(&press_args()).unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let said = content_text(out);
    assert!(said.contains("action ran"), "{said}");
    assert!(said.contains("capture failed"), "{said}");
}

#[tokio::test]
async fn a_closed_window_action_keeps_its_note_when_list_windows_fails() {
    let (control, _) = scripted(vec![
        ("elementAction", Ok(json!({ "note": "closed dialog" }))),
        ("settle", Ok(json!({}))),
        ("windowState", Err("not_found|window 3 is gone")),
        ("listWindows", Err("display 7 ended")),
    ]);
    let out = act_on_element(
        decode(&press_args()).unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let said = content_text(out);
    assert!(said.contains("closed dialog"), "{said}");
    assert!(said.contains("closed window 3"), "{said}");
    assert!(said.contains("display 7 ended"), "{said}");
    assert!(said.contains("Do not repeat"), "{said}");
}

#[tokio::test]
async fn a_closed_window_action_keeps_list_and_note_when_screenshot_fails() {
    let (control, _) = scripted(vec![
        ("elementAction", Ok(json!({ "note": "saved and closed" }))),
        ("settle", Ok(json!({}))),
        ("windowState", Err("not_found|window 3 is gone")),
        (
            "listWindows",
            Ok(json!({
                "windows": [{ "windowId": 9, "app": "Safari" }],
                "strayed": [{ "windowId": 12, "app": "Safari", "placeable": true }]
            })),
        ),
        ("screenshot", Err("capture timed out")),
    ]);
    let out = act_on_element(
        decode(&press_args()).unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let said = content_text(out);
    assert!(said.contains("saved and closed"), "{said}");
    assert!(said.contains("closed window 3"), "{said}");
    assert!(said.contains("Safari"), "{said}");
    assert!(said.contains("12"), "{said}");
    assert!(said.contains("capture timed out"), "{said}");
    assert!(said.contains("Do not repeat"), "{said}");
}

/// ADR 0030: `computer` applies to the whole display, so passing `window_id`
/// fails upfront rather than silently broadening `turn: "done"` to other windows.
#[tokio::test]
async fn computer_rejects_window_id_instead_of_releasing_whole_display() {
    let session = Session {
        key: "k".into(),
        client: "test".into(),
        folder: "proj".into(),
    };
    for bad in [
        json!({ "display_id": 7, "action": "screenshot", "window_id": 12, "turn": "done" }),
        json!({ "display_id": 7, "action": "screenshot", "window_id": "x", "turn": "use" }),
    ] {
        let (control, called) = scripted(vec![
            ("screenshot", Ok(shot())),
            ("setDisposition", Ok(json!({}))),
        ]);
        let err = run(
            "computer",
            &object(bad),
            &session,
            &control,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("computer with window_id must be rejected");
        assert!(err.message.contains("set_disposition"), "{}", err.message);
        assert!(called.lock().is_empty(), "{:?}", *called.lock());
    }

    for ok_args in [
        json!({ "display_id": 7, "action": "screenshot", "turn": "done" }),
        json!({ "display_id": 7, "action": "screenshot", "window_id": null, "turn": "done" }),
    ] {
        let (control, called) = scripted(vec![
            ("screenshot", Ok(shot())),
            ("setDisposition", Ok(json!({}))),
        ]);
        let ok = run(
            "computer",
            &object(ok_args),
            &session,
            &control,
            CancellationToken::new(),
        )
        .await;
        assert!(ok.is_ok(), "{:?}", ok.err());
        assert_eq!(*called.lock(), ["screenshot", "setDisposition"]);
    }
}

#[tokio::test]
async fn use_display_and_act_on_element_forward_intent_fields() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let received = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<(String, Value)>::new()));
    let seen = received.clone();
    let link = crate::control::AppLink::InProcess(std::sync::Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (mut app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let seen = seen.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(app_reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                let result = match method.as_str() {
                    "useDisplay" => {
                        seen.lock().push((method, request["params"].clone()));
                        json!({ "displayId": 1, "displayKind": "user", "name": "Main", "isMain": true, "width": 1440, "height": 900, "scale": 2.0, "reused": false, "screens": [] })
                    }
                    "elementAction" => {
                        seen.lock().push((method, request["params"].clone()));
                        json!({})
                    }
                    _ => json!({}),
                };
                let mut out =
                    serde_json::to_string(&json!({ "id": request["id"], "result": result }))
                        .unwrap();
                out.push('\n');
                if app_writes.write_all(out.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        (
            Box::new(host_reads) as crate::endpoint::Reader,
            Box::new(host_writes) as crate::endpoint::Writer,
        )
    }));
    let control = Control::new(link, std::sync::Arc::default());
    let session = Session {
        key: "s1".into(),
        client: "Codex".into(),
        folder: "repo".into(),
    };
    let ud_args = json!({ "screen": "main", "purpose": "1 Dock click", "expect_seconds": 10 });
    use_display(
        decode(ud_args.as_object().unwrap()).unwrap(),
        &session,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let act_args = object(
        json!({ "display_id": 1, "window_id": 9, "element": 3, "action": "press", "result": "none", "purpose": "press button", "expect_seconds": 5 }),
    );
    run(
        "act_on_element",
        &act_args,
        &session,
        &control,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let calls = received.lock();
    assert_eq!(calls[0].0, "useDisplay");
    assert_eq!(calls[0].1["purpose"], "1 Dock click");
    assert_eq!(calls[0].1["expectSeconds"], 10);
    assert_eq!(calls[1].0, "elementAction");
    assert_eq!(calls[1].1["purpose"], "press button");
    assert_eq!(calls[1].1["expectSeconds"], 5);
}
