use super::args;
use crate::control::Object;
use crate::tools::args::decode;
use crate::tools::displays::{end_output, end_reply_output};
use crate::tools::windows::{
    access_output, disposition_output, launch_output, place_output, window_access_params,
};
use crate::tools::{definitions, read_only};
use serde_json::{Value, json};

#[test]
fn end_output_says_what_waits_for_review_and_what_went_back() {
    let list = |windows: Value| -> Object {
        json!({ "windows": windows, "scale": 1.0 })
            .as_object()
            .unwrap()
            .clone()
    };
    let out = end_output(&list(json!([
        { "windowId": 1, "app": "Safari", "origin": "launched", "disposition": "keep" },
        { "windowId": 2, "app": "TextEdit", "origin": "placed", "disposition": null },
        { "windowId": 3, "app": "Notes", "origin": "handedOver", "disposition": null },
        { "windowId": 4, "app": "Safari", "origin": "launched", "offDisplay": true }
    ])));
    assert_eq!(out["returned"], json!([3]));
    assert_eq!(out["review"].as_array().unwrap().len(), 2, "{out}");
    assert_eq!(out["review"][0]["window_id"], 1);
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("review its 2 windows"), "{note}");
    assert!(note.contains("1 had no disposition"), "{note}");
    assert!(note.contains("go back to them"), "{note}");
    let empty = end_output(&list(json!([])));
    assert_eq!(empty["review"], json!([]));
    assert!(
        empty["note"].as_str().unwrap().contains("closed"),
        "{empty}"
    );
}

#[test]
fn hints_say_which_tools_reach_beyond_the_mac_and_which_only_read() {
    let tools = definitions();
    for tool in &tools {
        let name = tool["name"].as_str().unwrap();
        let open = tool["annotations"]["openWorldHint"] == true;
        assert_eq!(
            open,
            matches!(name, "launch_app" | "report_issue"),
            "{name}"
        );
    }
    assert!(read_only("list_windows") && read_only("get_window_state"));
    assert!(!read_only("computer") && !read_only("launch_app"));
    assert!(!read_only("no_such_tool"));
}

#[test]
fn wait_for_change_says_its_default_and_cap() {
    let tools = definitions();
    let wait = tools
        .iter()
        .find(|t| t["name"] == "wait_for_change")
        .unwrap();
    let description = wait["description"].as_str().unwrap();
    assert!(
        description.contains("30 by default and at most 120"),
        "{description}"
    );
    assert!(
        description.contains("(+ new, ~ changed, - gone)"),
        "{description}"
    );
    let props = &wait["inputSchema"]["properties"];
    assert_eq!(props["appears"]["additionalProperties"], false);
    assert!(props["root"].is_object() && props["max_depth"].is_object());
}

#[test]
fn place_output_reports_the_frame_and_what_the_app_refused() {
    let reply = |w: Value| json!({ "window": w }).as_object().unwrap().clone();
    let asked = [
        ("x", None),
        ("y", None),
        ("width", Some(600.0)),
        ("height", Some(400.0)),
    ];
    let took = place_output(
        &reply(json!({ "x": 10, "y": 30, "width": 600, "height": 400 })),
        &asked,
    );
    assert_eq!(took["window"]["width"], 600);
    assert!(took.get("note").is_none());
    // An app with a 700-wide minimum.
    let clamped = place_output(
        &reply(json!({ "x": 10, "y": 30, "width": 700, "height": 400 })),
        &asked,
    );
    let note = clamped["note"].as_str().unwrap();
    assert!(note.contains("width 700 for 600"), "{note}");
    assert!(!note.contains("height"), "{note}");
    // A top-strip constraint can shrink an omitted height while the
    // explicitly requested width still matches. It must still be disclosed.
    let constrained = place_output(
        json!({ "window": { "x": 0, "y": 31, "width": 600, "height": 817 }, "frameConstrained": true }).as_object().unwrap(),
        &[("x", None), ("y", None), ("width", Some(600.0)), ("height", None)],
    );
    assert!(
        constrained["note"]
            .as_str()
            .unwrap_or_default()
            .contains("reserved menu bar strip")
    );
    // Another session's window the user gave.
    let taken = place_output(
        json!({ "takenFrom": "Claude Code · task B" })
            .as_object()
            .unwrap(),
        &[("x", None), ("y", None), ("width", None), ("height", None)],
    );
    assert_eq!(taken["taken_from"], "Claude Code · task B");
    assert!(
        taken["note"]
            .as_str()
            .unwrap()
            .contains("Claude Code · task B was using")
    );
    // A handed-over window says which it is, and whether it came from
    // the Dock (#221).
    let handed = place_output(
        json!({ "handedOver": true, "windowId": 72281, "title": "Field", "fromDock": true, "by": "chat" })
            .as_object()
            .unwrap(),
        &[("x", None), ("y", None), ("width", None), ("height", None)],
    );
    assert_eq!(handed["windowId"], 72281);
    assert_eq!(handed["title"], "Field");
    assert_eq!(handed["fromDock"], true);
    assert!(handed.get("by").is_none());
    // A closed window its app reopened says so (#413).
    let reopened = place_output(
        json!({ "windowId": 7, "reopened": true })
            .as_object()
            .unwrap(),
        &[("x", None), ("y", None), ("width", None), ("height", None)],
    );
    assert_eq!(reopened["reopened"], true);
    assert_eq!(reopened["windowId"], 7);
    // A window the Autonomy Mode took says so (ADR 0025).
    let by_mode = place_output(
        json!({ "handedOver": true, "by": "mode", "authority": "mode", "autonomyMode": "auto" })
            .as_object()
            .unwrap(),
        &[("x", None), ("y", None), ("width", None), ("height", None)],
    );
    assert_eq!(by_mode["authority"], "mode");
    assert_eq!(by_mode["autonomyMode"], "auto");
    // A plain place has no frame to compare.
    assert_eq!(
        place_output(
            &Object::new(),
            &[("x", None), ("y", None), ("width", None), ("height", None)]
        ),
        json!({ "placed": true })
    );
}

#[test]
fn launch_output_says_why_and_whether_it_ran() {
    let placed = launch_output(&json!({ "window": { "windowId": 7 }, "wasRunning": true }));
    assert_eq!(placed["wasRunning"], true);
    assert_eq!(placed["window"]["windowId"], 7);
    assert!(placed.get("note").is_none());
    let single = launch_output(&json!({
        "window": { "windowId": 8 },
        "wasRunning": true,
        "reason": "already_running",
    }));
    assert_eq!(single["window"]["windowId"], 8);
    assert_eq!(single["reason"], "already_running");
    assert!(single["note"].as_str().unwrap().contains("one instance"));
    let held = launch_output(&json!({
        "window": { "windowId": 9 },
        "wasRunning": true,
        "reason": "display_window",
    }));
    assert_eq!(held["window"]["windowId"], 9);
    assert_eq!(held["wasRunning"], true);
    assert_eq!(held["reason"], "display_window");
    assert!(
        held["note"]
            .as_str()
            .unwrap()
            .contains("already on your display")
    );
    for reason in [
        "still_starting",
        "existing_window",
        "opened_as_tab",
        "no_new_window",
        "app_busy",
        "menus_unreadable",
        "still_opening",
        "just_started",
        "reopen_failed",
        "reopen_needs_consent",
    ] {
        let none =
            launch_output(&json!({ "wasRunning": reason != "still_starting", "reason": reason }));
        assert!(none["window"].is_null());
        assert_eq!(none["reason"], reason);
        assert!(none["wasRunning"].is_boolean());
        let note = none["note"].as_str().unwrap();
        assert!(note.len() > 40, "{reason}");
        if matches!(reason, "no_new_window" | "menus_unreadable") {
            assert!(note.contains("place_window"), "{reason}");
        }
    }
}

#[test]
fn launch_output_carries_the_turns_the_app_reports() {
    for reason in ["no_new_window", "app_busy", "menus_unreadable"] {
        let turns = json!([{ "w": 5, "app": "Field", "st": "held", "peer": "Codex · Two screens", "pst": "use", "s": 3 }]);
        let held = launch_output(&json!({ "wasRunning": true, "reason": reason, "turns": turns }));
        assert_eq!(held["turns"], turns, "{reason}");
        assert_eq!(held["reason"], reason);
        let note = held["note"].as_str().unwrap();
        assert!(
            note.contains("place_window") && note.contains("Don't ask the user to quit"),
            "{note}"
        );
    }
    // A failed reopen says the app has no open window, and never sends
    // the agent to the user.
    let reopen = launch_output(&json!({ "wasRunning": true, "reason": "reopen_failed" }));
    let note = reopen["note"].as_str().unwrap();
    assert!(note.contains("no window open"), "{note}");
    assert!(!note.contains("on the user's screen"), "{note}");
    assert!(!note.to_lowercase().contains("ask the user"), "{note}");
    let alone = launch_output(&json!({ "wasRunning": true, "reason": "no_new_window" }));
    assert!(alone.get("turns").is_none());
}

#[test]
fn launch_output_says_where_the_window_is_and_never_sends_the_agent_to_the_user() {
    // 2026-12-11: WeChat's window sat on a display the user made, and
    // the note said it was on the user's screen and that place_window
    // asks them. The note says where it is and that place_window takes
    // or asks for it itself.
    for reason in ["no_new_window", "app_busy", "menus_unreadable"] {
        let on = json!([{ "display": "Agent Screen 1", "holder": "unheld" }]);
        let away = launch_output(&json!({ "wasRunning": true, "reason": reason, "windowsOn": on }));
        assert_eq!(away["windowsOn"], on);
        let note = away["note"].as_str().unwrap();
        assert!(
            note.contains("not on the user's screen but on Agent Screen 1 (an Agent Display no agent session uses)"),
            "{note}"
        );
        assert!(
            note.contains("place_window") && note.contains("Autonomy Mode"),
            "{note}"
        );
        assert!(!note.to_lowercase().contains("ask the user"), "{note}");
        assert!(!note.contains("window open on the user's screen"), "{note}");
    }
    for reason in [
        "no_new_window",
        "app_busy",
        "menus_unreadable",
        "existing_window",
    ] {
        let note = launch_output(&json!({ "wasRunning": true, "reason": reason }))["note"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(!note.contains("Agent Screen asks the user for"), "{note}");
    }
}

#[test]
fn launch_output_does_not_loop_to_place_window_when_only_hosted_panel_exists() {
    let on = json!([{
        "display": "Agent Screen 1",
        "holder": "review",
        "hostedPanelsOnly": true
    }]);
    let away = launch_output(&json!({
        "wasRunning": true,
        "reason": "no_new_window",
        "windowsOn": on
    }));
    assert_eq!(away["windowsOn"], on);
    let note = away["note"].as_str().unwrap();
    assert!(
        note.contains("only open or save panels hosted out of process"),
        "{note}"
    );
    assert!(note.contains("Agent Screen 1"), "{note}");
    assert!(
        note.contains("ask the user to review and dismiss them on that display"),
        "{note}"
    );
    assert!(!note.contains("Call place_window"), "{note}");
}

#[test]
fn launch_output_hosted_panels_note_handles_plural_and_foreign_holders() {
    let note_for = |on: Value| {
        launch_output(&json!({ "wasRunning": true, "reason": "no_new_window", "windowsOn": on }))
            ["note"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // Multiple Review Displays use plural wording and name the user.
    let note = note_for(json!([
        { "display": "Agent Screen 1", "holder": "review", "hostedPanelsOnly": true },
        { "display": "Agent Screen 2", "holder": "review", "hostedPanelsOnly": true }
    ]));
    assert!(
        note.contains("Agent Screen 1")
            && note.contains("Agent Screen 2")
            && note.contains("ask the user to review and dismiss them on those displays")
            && !note.contains("that display")
            && !note.contains("Call place_window"),
        "{note}"
    );

    // Mixed review + own display separates agent dismissal from user review.
    let own_and_review = note_for(json!([
        { "display": "Agent Screen 1", "holder": "review", "hostedPanelsOnly": true },
        { "display": "Agent Screen 2", "holder": "mine", "hostedPanelsOnly": true }
    ]));
    assert!(
        own_and_review.contains("dismiss panels on your displays")
            && own_and_review
                .contains("ask the user to review and dismiss panels on ended displays")
            && !own_and_review.contains("Call place_window"),
        "{own_and_review}"
    );

    // Foreign session's display never tells the agent to dismiss it.
    let foreign = note_for(json!([
        { "display": "Agent Screen 2", "holder": "otherSession", "hostedPanelsOnly": true }
    ]));
    assert!(
        foreign.contains("wait for the other agent session")
            && !foreign.contains("dismiss")
            && !foreign.contains("Call place_window"),
        "{foreign}"
    );

    // Mixed foreign + review waits on the foreign session and asks the user for ended displays.
    let mixed = note_for(json!([
        { "display": "Agent Screen 1", "holder": "review", "hostedPanelsOnly": true },
        { "display": "Agent Screen 2", "holder": "otherSession", "hostedPanelsOnly": true }
    ]));
    assert!(
        mixed.contains("wait for the other agent session")
            && mixed.contains("ask the user to review and dismiss panels on ended displays")
            && !mixed.contains("Call place_window"),
        "{mixed}"
    );

    // Unmanaged display notes that Agent Screen doesn't manage it and names the user.
    let unmanaged = note_for(json!([
        { "display": "Built-in Retina Display", "holder": "other", "hostedPanelsOnly": true }
    ]));
    assert!(
        unmanaged.contains("doesn't manage")
            && unmanaged.contains("ask the user to dismiss the panels on that display")
            && !unmanaged.contains("Call place_window"),
        "{unmanaged}"
    );
}

#[test]
fn launch_output_marks_a_shared_browser() {
    let placed = launch_output(&json!({ "window": { "windowId": 7 }, "wasRunning": true }));
    let shared = launch_output(&json!({
        "window": { "windowId": 9 }, "wasRunning": true, "shared": true,
    }));
    assert_eq!(shared["shared"], true);
    let note = shared["note"].as_str().unwrap();
    assert!(note.contains("user's own browser") && note.contains("Google Chrome"));
    assert!(placed.get("shared").is_none());
}

#[test]
fn twenty_tools_with_object_schemas() {
    let tools = definitions();
    assert_eq!(tools.len(), 20);
    let diagnostics = tools
        .iter()
        .find(|t| t["name"] == "get_diagnostics")
        .unwrap();
    assert_eq!(diagnostics["annotations"]["readOnlyHint"], true);
    assert_eq!(diagnostics["inputSchema"]["properties"], json!({}));
    assert_eq!(diagnostics["inputSchema"]["required"], json!([]));
    for tool in &tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{}", tool["name"]);
    }
    // Gemini's function-calling schema converter has refused anyOf.
    for name in ["report_issue", "use_display"] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let schema = tool["inputSchema"].to_string();
        assert!(
            !schema.contains("anyOf") && !schema.contains("oneOf"),
            "{name}: {schema}"
        );
    }
}

#[test]
fn current_schema_exposes_frame_recovery_and_separate_profile_signins() {
    let tools = definitions();
    let place = tools
        .iter()
        .find(|tool| tool["name"] == "place_window")
        .unwrap();
    for key in ["x", "y", "width", "height"] {
        assert_eq!(place["inputSchema"]["properties"][key]["type"], "number");
    }
    let description = place["description"].as_str().unwrap();
    assert!(description.contains("reserved menu bar strip"));
    assert!(description.contains(
        "For a window already on this display, no frame arguments leaves its frame unchanged"
    ));
    let launch = tools
        .iter()
        .find(|tool| tool["name"] == "launch_app")
        .unwrap();
    assert!(
        launch["description"]
            .as_str()
            .unwrap()
            .contains("does not reuse the user's existing login session")
    );
}

#[test]
fn only_create_display_loads_upfront() {
    let upfront: Vec<_> = definitions()
        .into_iter()
        .filter(|tool| tool["_meta"]["anthropic/alwaysLoad"] == true)
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(upfront, ["create_display"]);
}

#[test]
fn coordinate_copy_uses_screenshot_pixels() {
    let tools = definitions();
    let description = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name}"))["description"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let create = description("create_display");
    assert!(create.contains("screenshot pixels"), "{create}");
    assert!(create.contains("scale"), "{create}");
    let list = description("list_windows");
    assert!(list.contains("screenshot pixels"), "{list}");
    assert!(list.contains("scale"), "{list}");
    let state = description("get_window_state");
    assert!(state.contains("screenshot pixels"), "{state}");
    assert!(!state.contains("display coordinates"), "{state}");
}

#[test]
fn grant_and_return_need_the_users_words_and_a_target() {
    let check = |v: Value| {
        decode(&args(v))
            .and_then(window_access_params)
            .map(|req| serde_json::to_value(req).unwrap())
    };
    let words = "你可以用我的 Safari 窗口";
    let err = check(json!({ "display_id": 1, "action": "grant", "apps": ["Safari"] })).unwrap_err();
    assert!(err.message.contains("user_instruction"), "{}", err.message);
    assert!(
        check(json!({ "display_id": 1, "action": "grant", "user_instruction": words })).is_err()
    );
    assert!(
        check(json!({ "display_id": 1, "action": "grant", "all": true, "apps": ["Safari"], "user_instruction": words }))
            .is_err()
    );
    assert!(
        check(
            json!({ "display_id": 1, "action": "grant", "user_instruction": "   ", "all": true })
        )
        .is_err(),
        "blank words are no words"
    );
    let grant = check(json!({ "display_id": 1, "action": "grant", "apps": [" Safari "], "user_instruction": format!(" {words} ") })).unwrap();
    assert_eq!(grant["apps"], json!(["Safari"]));
    assert_eq!(grant["userInstruction"], words);
    assert_eq!(grant["displayId"], 1);
    assert!(
        check(
            json!({ "display_id": 1, "action": "grant", "apps": [""], "user_instruction": words })
        )
        .is_err()
    );

    assert!(check(json!({ "display_id": 1, "action": "return", "all": true })).is_err());
    assert!(
        check(json!({ "display_id": 1, "action": "return", "user_instruction": "还给我" }))
            .is_err()
    );
    assert!(
        check(json!({ "display_id": 1, "action": "return", "all": true, "window_id": 4, "user_instruction": "还给我" }))
            .is_err()
    );
    let back = check(json!({ "display_id": 1, "action": "return", "window_id": 4, "user_instruction": "还给我" })).unwrap();
    assert_eq!(back["windowId"], 4);

    // Taking access back needs no words, and nothing else does either.
    assert_eq!(
        check(json!({ "display_id": 1, "action": "revoke" })).unwrap()["apps"],
        Value::Null
    );
    assert!(check(json!({ "display_id": 1, "action": "status" })).is_ok());
    assert!(check(json!({ "display_id": 1, "action": "take" })).is_err());
}

#[test]
fn access_output_passes_the_status_through() {
    let status = args(json!({
        "scope": "apps",
        "apps": [{ "bundleId": "com.apple.Safari", "name": "Safari" }],
        "paused": false,
        "excluded": [],
        "handovers": [],
        "lastInstruction": null,
        "changed": true
    }));
    let out = access_output("grant", status.clone());
    assert_eq!(out["apps"][0]["bundleId"], "com.apple.Safari");
    assert!(out["note"].as_str().unwrap().contains("didn't check"));
    let mut none = status.clone();
    none.insert("changed".into(), json!(false));
    assert_eq!(access_output("revoke", none)["note"], "Nothing to revoke.");
    assert!(
        access_output("status", status.clone())
            .get("note")
            .is_none()
    );
    let mut stuck = status;
    stuck.insert("returned".into(), json!([]));
    stuck.insert("stuck".into(), json!([4]));
    stuck.insert("warning".into(), json!("For an older MCP."));
    let out = access_output("return", stuck);
    assert_eq!(out["stuck"], json!([4]));
    assert!(out["note"].as_str().unwrap().contains("didn't leave"));
    assert!(out.get("warning").is_none(), "said once, in the note");
}

#[test]
fn create_display_tells_agent_to_share_preview_url() {
    let tools = definitions();
    let create = tools
        .iter()
        .find(|t| t["name"] == "create_display")
        .unwrap();
    let description = create["description"].as_str().unwrap();
    assert!(description.contains("preview_url"), "{description}");
    assert!(
        description.contains("give preview_url to the user"),
        "{description}"
    );
}

#[test]
fn use_display_schema_exposes_screen_selection_without_always_load() {
    let tools = definitions();
    let use_disp = tools
        .iter()
        .find(|t| t["name"] == "use_display")
        .expect("use_display tool");
    assert!(use_disp.get("_meta").is_none());
    let props = &use_disp["inputSchema"]["properties"];
    assert!(props.get("action").is_none());
    assert!(props.get("display_id").is_none());
    assert_eq!(props["screen"]["type"], "string");
    assert_eq!(props["screen_id"]["type"], "integer");
    assert_eq!(props["title"]["type"], "string");
    assert_eq!(props["purpose"]["type"], "string");
    assert_eq!(props["expect_seconds"]["type"], "integer");

    let act = tools
        .iter()
        .find(|t| t["name"] == "act_on_element")
        .expect("act_on_element tool");
    let act_props = &act["inputSchema"]["properties"];
    assert_eq!(act_props["purpose"]["type"], "string");
    assert_eq!(act_props["expect_seconds"]["type"], "integer");
}

#[test]
fn end_reply_output_separates_user_display_from_virtual_review() {
    let user = end_reply_output(&args(json!({
        "ended": true,
        "displayKind": "user",
        "note": "Detached from the user's screen. No window was closed or moved.",
        "windows": [{ "windowId": 99, "app": "1Password" }],
    })));
    assert_eq!(user["ended"], true);
    assert_eq!(user["display_kind"], "user");
    assert!(user.get("review").is_none());
    assert!(user.get("returned").is_none());
    assert!(user["note"].as_str().unwrap().contains("Detached"));

    let virt = end_reply_output(&args(json!({
        "ended": true,
        "displayKind": "virtual",
        "windows": [{ "windowId": 1, "app": "Safari", "origin": "launched", "disposition": "keep" }],
    })));
    assert_eq!(virt["ended"], true);
    assert_eq!(virt["review"][0]["window_id"], 1);
}

#[test]
fn end_reply_output_reports_explicit_transaction_states_without_premature_returned() {
    let returning = end_reply_output(&args(json!({
        "ended": true,
        "displayKind": "virtual",
        "state": "returning",
        "review": [],
        "returning": [30],
        "returned": [],
        "transit": [],
        "failed": [],
        "windows": [],
    })));
    assert_eq!(returning["state"], "returning");
    assert_eq!(returning["returning"], json!([30]));
    assert_eq!(returning["returned"], json!([]));
    assert!(
        returning["note"]
            .as_str()
            .unwrap()
            .contains("still returning")
    );

    let transit = end_reply_output(&args(json!({
        "ended": true,
        "displayKind": "virtual",
        "state": "transit",
        "review": [],
        "returning": [],
        "returned": [],
        "transit": [30],
        "transitDisplayId": 7,
        "failed": [],
        "windows": [],
    })));
    assert_eq!(transit["state"], "transit");
    assert_eq!(transit["transit"], json!([30]));
    assert_eq!(transit["transit_display_id"], json!(7));
    assert_eq!(transit["returned"], json!([]));
    assert!(
        transit["note"]
            .as_str()
            .unwrap()
            .contains("Transit Display")
    );

    let failed = end_reply_output(&args(json!({
        "ended": true,
        "displayKind": "virtual",
        "state": "failed",
        "review": [{ "windowId": 1, "app": "Safari", "origin": "launched", "disposition": "keep" }],
        "returning": [],
        "returned": [20],
        "transit": [],
        "failed": [{ "windowId": 30, "app": "Notes", "reason": "window stayed on display" }],
        "windows": [],
    })));
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["returned"], json!([20]));
    assert_eq!(
        failed["failed"],
        json!([{ "window_id": 30, "app": "Notes", "reason": "window stayed on display" }])
    );
    assert_eq!(failed["review"][0]["window_id"], 1);
    assert!(
        failed["note"]
            .as_str()
            .unwrap()
            .contains("failed to return")
    );

    let review = end_reply_output(&args(json!({
        "ended": true,
        "displayKind": "virtual",
        "state": "review",
        "review": [{ "windowId": 1, "app": "Safari", "origin": "launched", "disposition": null }],
        "returning": [],
        "returned": [20],
        "transit": [21],
        "transitDisplayId": 9,
        "failed": [],
        "windows": [],
    })));
    assert_eq!(review["state"], "review");
    assert_eq!(review["returned"], json!([20]));
    assert_eq!(review["transit"], json!([21]));
    assert_eq!(review["transit_display_id"], json!(9));
    let review_note = review["note"].as_str().unwrap();
    assert!(review_note.contains("review its 1 window"), "{review_note}");
    assert!(review_note.contains("Transit Display"), "{review_note}");

    let returned = end_reply_output(&args(json!({
        "ended": true,
        "displayKind": "virtual",
        "state": "returned",
        "review": [],
        "returning": [],
        "returned": [20],
        "transit": [],
        "failed": [],
        "windows": [],
    })));
    assert_eq!(returned["state"], "returned");
    assert_eq!(returned["returned"], json!([20]));
    assert!(
        returned["note"]
            .as_str()
            .unwrap()
            .contains("returned to them")
    );
}

#[test]
fn a_refused_turn_leaves_the_disposition_and_says_why() {
    let reply = serde_json::from_value(json!({
        "handedOver": false,
        "turnRefused": "window 5 is on your display 9, not on display 8"
    }))
    .unwrap();
    let out = disposition_output(
        &reply,
        json!({ "disposition": "close", "turn": "done", "purpose": "send" }),
    );
    assert_eq!(out["disposition"], "close");
    assert!(out.get("turn").is_none(), "{out}");
    assert!(out.get("purpose").is_none(), "{out}");
    assert!(
        out["turn_refused"]
            .as_str()
            .is_some_and(|m| m.contains("display 9")),
        "{out}"
    );
    let kept = disposition_output(&serde_json::Map::new(), json!({ "turn": "done" }));
    assert_eq!(kept, json!({ "turn": "done" }));
}

#[test]
fn launch_output_explains_native_tabs_even_with_a_turn() {
    let reply = launch_output(
        &json!({"reason": "opened_as_tab", "wasRunning": true, "tabOnAgentDisplay": true, "tabClosed": true, "turns": [{"w": 5}]}),
    );
    assert_eq!(reply["turns"][0]["w"], 5);
    let note = reply["note"].as_str().unwrap();
    for text in [
        "tab",
        "another Agent Display",
        "Nothing was moved",
        "closed only the extra tab",
        "place_window",
    ] {
        assert!(note.contains(text), "{note}");
    }
    let unconfirmed = launch_output(
        &json!({"reason": "opened_as_tab", "tabOnAgentDisplay": false, "tabClosed": false}),
    );
    let note = unconfirmed["note"].as_str().unwrap();
    assert!(note.contains("user's screen") && note.contains("could not confirm"));
}
