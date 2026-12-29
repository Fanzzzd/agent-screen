use super::{ScriptStep, args, call, methods, scripted, shot};
use crate::control::{ControlError, Object};
use crate::tools::Output;
use serde_json::{Value, json};

fn known_steps() -> Object {
    args(json!({
        "display_id": 7, "action": "left_click", "coordinate": [10, 20],
        "then": [
            { "action": "type", "text": "Ada" },
            { "action": "scroll", "coordinate": [30, 40], "scroll_amount": 5 },
        ],
    }))
}

#[tokio::test]
async fn run_in_one_call_with_one_picture_and_keep_their_notes() {
    let (control, calls) = scripted(vec![
        ("click", Ok(json!({ "note": "A pop-up opened." }))),
        ("settle", Ok(json!({}))),
        ("type", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("scroll", Ok(json!({}))),
        ("screenshot", Ok(shot())),
    ]);
    let Output::Content(content) = call("computer", &known_steps(), &control).await.unwrap() else {
        panic!("computer answers with content");
    };
    assert_eq!(
        methods(&calls),
        ["click", "settle", "type", "settle", "scroll", "screenshot"]
    );
    let notes = content[0]["text"].as_str().unwrap();
    assert!(
        notes.starts_with("Action 1 (left_click): ") && notes.contains("A pop-up opened."),
        "{notes}"
    );
    assert_eq!(content.iter().filter(|c| c["type"] == "image").count(), 1);
}

#[tokio::test]
async fn may_wait_and_still_end_with_a_picture() {
    let (control, calls) = scripted(vec![
        ("click", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("screenshot", Ok(shot())),
    ]);
    let steps = args(json!({
        "display_id": 7, "action": "left_click", "coordinate": [10, 20],
        "then": [{ "action": "wait", "duration": 0.01 }],
    }));
    let Output::Content(content) = call("computer", &steps, &control).await.unwrap() else {
        panic!("computer answers with content");
    };
    assert_eq!(
        methods(&calls),
        ["click", "settle", "cursorPosition", "screenshot"]
    );
    assert_eq!(content.last().unwrap()["type"], "image");
}

#[tokio::test]
async fn stop_at_the_first_that_fails_and_say_what_ran() {
    let (control, calls) = scripted(vec![
        ("click", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("type", Err("takeover|the user has the display")),
    ]);
    let Err(error) = call("computer", &known_steps(), &control).await else {
        panic!("the second action fails");
    };
    assert_eq!(methods(&calls), ["click", "settle", "type"]);
    assert_eq!(error.code, "takeover");
    assert!(
        error.message.starts_with("Actions 1 to 1 of this call ran"),
        "{}",
        error.message
    );
}

async fn steps_fail(steps: Value, script: Vec<ScriptStep>) -> (ControlError, Vec<String>) {
    let (control, calls) = scripted(script);
    let Err(error) = call("computer", &args(steps), &control).await else {
        panic!("a step fails");
    };
    (error, methods(&calls))
}

#[tokio::test]
async fn stop_when_the_user_takes_over_between_two() {
    let (error, ran) = steps_fail(
        Value::Object(known_steps()),
        vec![
            ("click", Ok(json!({ "note": "A pop-up opened." }))),
            ("settle", Err("takeover|the user has the display")),
        ],
    )
    .await;
    assert_eq!(ran, ["click", "settle"]);
    assert_eq!(error.code, "takeover");
    insta::assert_snapshot!(error.message, @"
    Actions 1 to 1 of this call ran; don't repeat them. Then the follow-up settle failed: the user has the display
    A pop-up opened.
    ");
}

#[tokio::test]
async fn keep_what_a_half_sent_action_and_earlier_ones_said() {
    let (error, _) = steps_fail(
        Value::Object(known_steps()),
        vec![
            ("click", Ok(json!({ "note": "A pop-up opened." }))),
            ("settle", Ok(json!({}))),
            ("type", Err("failed|typed 2 of 3 characters, then stopped.")),
        ],
    )
    .await;
    insta::assert_snapshot!(error.message, @"
    Actions 1 to 1 of this call ran; don't repeat them. Action 2 (type) failed: typed 2 of 3 characters, then stopped.
    Action 1 (left_click): A pop-up opened.
    ");
}

#[tokio::test]
async fn are_all_checked_before_a_button_goes_down() {
    let (error, ran) = steps_fail(
        json!({
            "display_id": 7, "action": "left_mouse_down", "coordinate": [10, 20],
            "then": [{ "action": "mouse_move" }, { "action": "left_mouse_up" }],
        }),
        vec![],
    )
    .await;
    assert!(ran.is_empty());
    insta::assert_snapshot!(error.message, @"Nothing ran. Action 2: coordinate is required for mouse_move");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn have_their_keys_checked_before_a_button_goes_down() {
    let (error, ran) = steps_fail(
        json!({
            "display_id": 7, "action": "left_mouse_down", "coordinate": [10, 20],
            "then": [{ "action": "key", "text": "cmd+nope" }, { "action": "left_mouse_up" }],
        }),
        vec![],
    )
    .await;
    assert!(ran.is_empty());
    insta::assert_snapshot!(error.message, @r#"Nothing ran. Action 2: unknown key "nope""#);
}

#[tokio::test]
async fn say_when_the_button_may_still_be_down() {
    let (error, _) = steps_fail(
        json!({
            "display_id": 7, "action": "left_mouse_down", "coordinate": [10, 20],
            "then": [
                { "action": "mouse_move", "coordinate": [9000, 20] },
                { "action": "left_mouse_up" },
            ],
        }),
        vec![
            ("mouseDown", Ok(json!({}))),
            ("settle", Ok(json!({}))),
            ("move", Err("invalid|that is off the display")),
        ],
    )
    .await;
    insta::assert_snapshot!(error.message, @"
    Actions 1 to 1 of this call ran; don't repeat them. Action 2 (mouse_move) failed: that is off the display
    The left button may still be down: let go with left_mouse_up.
    ");
}

#[tokio::test]
async fn that_end_in_a_wait_settle_and_say_they_ran_without_a_picture() {
    let (control, calls) = scripted(vec![
        ("click", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("screenshot", Err("failed|no frame")),
    ]);
    let steps = args(json!({
        "display_id": 7, "action": "left_click", "coordinate": [10, 20],
        "then": [{ "action": "wait", "duration": 0.01 }],
    }));
    let Output::Content(content) = call("computer", &steps, &control).await.unwrap() else {
        panic!("computer answers with content");
    };
    assert_eq!(calls.lock()[3].1["settle"], true);
    insta::assert_snapshot!(content[0]["text"].as_str().unwrap(), @"Done on display 7. The action ran, but the follow-up screenshot failed: no frame. Do not repeat the action.");
}

#[tokio::test]
async fn that_finish_tell_the_app_last_and_say_when_it_refuses() {
    let (control, calls) = scripted(vec![
        ("click", Ok(json!({}))),
        ("screenshot", Ok(shot())),
        ("setDisposition", Ok(json!({}))),
        ("finishDisplay", Err("call end_display when done")),
    ]);
    let last = args(json!({
        "display_id": 7, "action": "left_click", "coordinate": [10, 20], "turn": "free", "finish": "close",
    }));
    let Output::Content(content) = call("computer", &last, &control).await.unwrap() else {
        panic!("computer answers with content");
    };
    assert_eq!(
        methods(&calls),
        ["click", "screenshot", "setDisposition", "finishDisplay"]
    );
    assert_eq!(calls.lock()[3].1["disposition"], "close");
    insta::assert_snapshot!(content[0]["text"].as_str().unwrap(), @"The display stays open: call end_display when done");
}

#[tokio::test]
async fn that_fail_leave_the_display_unfinished() {
    let (control, calls) = scripted(vec![("click", Err("no window there"))]);
    let last = args(json!({
        "display_id": 7, "action": "left_click", "coordinate": [10, 20], "finish": "close",
    }));
    assert!(call("computer", &last, &control).await.is_err());
    assert_eq!(methods(&calls), ["click"]);
}
