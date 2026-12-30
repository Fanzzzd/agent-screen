//! Tests for `launch_app` MCP output formatting: typed Launch Coordinator
//! outcomes, structured metadata propagation, and legacy wire compatibility.

use super::super::windows::launch_output;
use super::{args, call, methods, scripted};
use crate::session::Session;
use crate::tools::{Output, run};
use serde_json::json;
use tokio_util::sync::CancellationToken;

#[test]
fn launch_output_surfaces_launched_unsupported_pending_and_timed_out() {
    // 1. Launched
    let launched = launch_output(&json!({
        "window": { "windowId": 10, "app": "Safari" },
        "wasRunning": false,
        "outcome": "launched",
        "launchId": 1,
    }));
    assert_eq!(launched["outcome"], "launched");
    assert_eq!(launched["launch_id"], 1);
    assert_eq!(launched["window"]["windowId"], 10);
    assert!(launched.get("pending_late_window").is_none());
    assert!(launched.get("intervention").is_none());

    // 2. Unsupported
    let unsupported = launch_output(&json!({
        "wasRunning": true,
        "reason": "no_new_window",
        "outcome": "unsupported",
        "launchId": 2,
    }));
    assert_eq!(unsupported["outcome"], "unsupported");
    assert_eq!(unsupported["launch_id"], 2);
    assert_eq!(unsupported["reason"], "no_new_window");
    assert!(unsupported["window"].is_null());

    // 3. RequestedPending with late-window correlation active
    let pending = launch_output(&json!({
        "wasRunning": false,
        "reason": "still_starting",
        "outcome": "requested_pending",
        "launchId": 3,
        "pendingLateWindow": true,
    }));
    assert_eq!(pending["outcome"], "requested_pending");
    assert_eq!(pending["launch_id"], 3);
    assert_eq!(pending["pending_late_window"], true);
    assert_eq!(pending["reason"], "still_starting");

    // 4. TimedOut (both with and without pending late window)
    let timed_out = launch_output(&json!({
        "wasRunning": true,
        "reason": "settle_timeout",
        "outcome": "timed_out",
        "launchId": 4,
    }));
    assert_eq!(timed_out["outcome"], "timed_out");
    assert_eq!(timed_out["launch_id"], 4);
    assert_eq!(timed_out["reason"], "settle_timeout");
    assert!(timed_out["note"].as_str().unwrap().contains("timeout"));
    assert!(timed_out.get("pending_late_window").is_none());

    let timed_out_pending = launch_output(&json!({
        "wasRunning": false,
        "reason": "settle_timeout",
        "outcome": "timed_out",
        "launchId": 5,
        "pendingLateWindow": true,
    }));
    assert_eq!(timed_out_pending["outcome"], "timed_out");
    assert_eq!(timed_out_pending["pending_late_window"], true);
    assert!(
        timed_out_pending["note"]
            .as_str()
            .unwrap()
            .contains("late-arriving window")
    );
}

#[test]
fn launch_output_surfaces_user_intervened_and_failed() {
    // 5. UserIntervened with explicit intervention cause
    for (intervention, expected_phrase) in [
        ("display_takeover", "wait_for_control"),
        ("window_taken_back", "took a window back"),
        ("display_closed_by_user", "closed the display"),
        ("user_acted_in_app", "user's screen"),
    ] {
        let out = launch_output(&json!({
            "wasRunning": false,
            "reason": "user_intervened",
            "outcome": "user_intervened",
            "intervention": intervention,
            "launchId": 6,
            "turns": [{ "w": 9, "app": "WeCom" }],
        }));
        assert_eq!(out["outcome"], "user_intervened");
        assert_eq!(out["intervention"], intervention);
        assert_eq!(out["reason"], "user_intervened");
        let note = out["note"].as_str().unwrap();
        assert!(note.contains(expected_phrase), "{intervention}: {note}");
        // User intervention note is never overwritten by HELD_NOTE even when turns exist.
        assert!(!note.contains("Don't ask the user to quit"), "{note}");
    }

    // 6. Failed
    let failed = launch_output(&json!({
        "wasRunning": false,
        "outcome": "failed",
        "launchId": 7,
    }));
    assert_eq!(failed["outcome"], "failed");
    assert_eq!(failed["reason"], "failed");
    assert_eq!(failed["launch_id"], 7);
    assert!(failed["note"].as_str().unwrap().contains("failed"));
}

#[test]
fn launch_output_derives_typed_outcomes_from_legacy_replies_without_outcome_field() {
    let cases = [
        (
            json!({ "window": { "windowId": 1 }, "wasRunning": false }),
            "launched",
        ),
        (
            json!({ "wasRunning": true, "reason": "no_new_window" }),
            "unsupported",
        ),
        (
            json!({ "wasRunning": true, "reason": "menus_unreadable" }),
            "unsupported",
        ),
        (
            json!({ "wasRunning": true, "reason": "opened_as_tab" }),
            "unsupported",
        ),
        (
            json!({ "wasRunning": true, "reason": "existing_window" }),
            "unsupported",
        ),
        (
            json!({ "wasRunning": true, "reason": "reopen_needs_consent" }),
            "unsupported",
        ),
        (
            json!({ "wasRunning": false, "reason": "still_starting" }),
            "requested_pending",
        ),
        (
            json!({ "wasRunning": true, "reason": "still_opening" }),
            "requested_pending",
        ),
        (
            json!({ "wasRunning": true, "reason": "just_started" }),
            "requested_pending",
        ),
        (
            json!({ "wasRunning": true, "reason": "app_busy" }),
            "requested_pending",
        ),
        (
            json!({ "wasRunning": true, "reason": "reopen_failed" }),
            "timed_out",
        ),
        (
            json!({ "wasRunning": false, "reason": "user_intervened" }),
            "user_intervened",
        ),
    ];
    for (reply, expected) in cases {
        let out = launch_output(&reply);
        assert_eq!(out["outcome"], expected, "reply={reply} out={out}");
        assert!(out.get("launch_id").is_none());
    }
}

#[tokio::test]
async fn launch_app_tool_round_trip_preserves_wire_fields_and_typed_outcome() {
    let (control, called) = scripted(vec![(
        "launchApp",
        Ok(json!({
            "window": null,
            "wasRunning": false,
            "reason": "user_intervened",
            "outcome": "user_intervened",
            "intervention": "display_takeover",
            "launchId": 42,
            "pid": 1234,
        })),
    )]);
    let session = Session {
        key: "k".into(),
        client: "test".into(),
        folder: "proj".into(),
    };
    let cancel = CancellationToken::new();
    let result = run(
        "launch_app",
        &args(json!({ "display_id": 2, "app": "WeCom" })),
        &session,
        &control,
        cancel,
    )
    .await
    .unwrap();
    let Output::Object(out) = result else {
        panic!("launch_app returns a JSON object");
    };
    assert_eq!(methods(&called), ["launchApp"]);
    assert_eq!(out["outcome"], "user_intervened");
    assert_eq!(out["intervention"], "display_takeover");
    assert_eq!(out["launch_id"], 42);
    assert_eq!(out["reason"], "user_intervened");
    assert_eq!(out["wasRunning"], false);
    assert!(out["window"].is_null());
}

#[tokio::test]
async fn launch_app_without_a_display_makes_one_and_shows_the_window() {
    let (control, called) = scripted(vec![
        (
            "createDisplay",
            Ok(
                json!({ "displayId": 7, "width": 1280, "height": 800, "scale": 1, "reused": false }),
            ),
        ),
        (
            "launchApp",
            Ok(json!({ "window": { "windowId": 5 }, "wasRunning": false, "outcome": "launched" })),
        ),
        (
            "screenshot",
            Ok(json!({
                "data": "AAAA", "mimeType": "image/jpeg", "popupNote": "A pop-up is open.",
                "strayed": [{ "app": "Notes", "windowId": 6 }],
            })),
        ),
    ]);
    let session = Session {
        key: "k".into(),
        client: "test".into(),
        folder: "proj".into(),
    };
    let result = run(
        "launch_app",
        &args(json!({ "app": "Notes" })),
        &session,
        &control,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    let Output::ObjectWithImage(out, image) = result else {
        panic!("a launch that shows a window returns its picture");
    };
    assert_eq!(
        methods(&called),
        ["createDisplay", "launchApp", "screenshot"]
    );
    assert_eq!(out["display"]["display_id"], 7);
    assert_eq!(out["window"]["windowId"], 5);
    assert_eq!(image["data"], "AAAA");
    let note = out["note"].as_str().unwrap();
    assert!(
        note.contains("A new Notes window, 6, opened on the user's screen")
            && note.ends_with("A pop-up is open."),
        "{note}"
    );
}

#[tokio::test]
async fn a_failed_launch_names_the_display_it_opened() {
    let (control, called) = scripted(vec![
        (
            "createDisplay",
            Ok(
                json!({ "displayId": 7, "width": 1280, "height": 800, "scale": 1, "reused": false }),
            ),
        ),
        ("launchApp", Err("not_found|no app named Nots")),
    ]);
    let Err(error) = call("launch_app", &args(json!({ "app": "Nots" })), &control).await else {
        panic!("the app does not exist");
    };
    assert_eq!(methods(&called), ["createDisplay", "launchApp"]);
    assert_eq!(error.code, "not_found");
    assert!(
        error.message.contains("no app named Nots") && error.message.contains("Display 7 is open"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn a_launch_says_when_the_user_takes_the_display_before_its_picture() {
    let (control, _) = scripted(vec![
        (
            "launchApp",
            Ok(json!({ "window": { "windowId": 5 }, "wasRunning": false, "outcome": "launched" })),
        ),
        ("screenshot", Err("takeover|the user has the display")),
    ]);
    let launch = args(json!({ "display_id": 7, "app": "Notes" }));
    let Output::Object(out) = call("launch_app", &launch, &control).await.unwrap() else {
        panic!("there is no picture");
    };
    assert_eq!(out["window"]["windowId"], 5);
    assert_eq!(
        out["note"],
        "The app opened, but its screenshot failed: the user has the display"
    );
}

#[tokio::test]
async fn a_launch_on_a_display_the_user_closed_does_not_say_to_try_it_again() {
    let (control, _) = scripted(vec![
        (
            "createDisplay",
            Ok(
                json!({ "displayId": 7, "width": 1280, "height": 800, "scale": 1, "reused": false }),
            ),
        ),
        ("launchApp", Err("ended|the user closed display 7")),
    ]);
    let trees = control.tree_epoch();
    let Err(error) = call("launch_app", &args(json!({ "app": "Notes" })), &control).await else {
        panic!("the display ended");
    };
    assert_eq!(error.code, "ended");
    assert!(control.tree_epoch() > trees, "its trees are dropped");
    assert!(!error.message.contains("try again"), "{}", error.message);
}
