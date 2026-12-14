//! The turn news an error reply carries reaches the agent once (#542).

use super::{args as object, scripted, shot};
use crate::control::{Control, ControlError, TURNS, Turns};
use crate::session::Session;
use crate::tools::{Output, run, with_turns};

/// The app's refusal of a turn: the `turns` line in its text, for an
/// older `AgentScreen mcp`, and the same entries as fields.
const REFUSED: &str = r#"{"code":"not_found","message":"window 5 is on display 9, another agent session's, not on display 7, so nothing changed. Only the display that has a window says its turn\nturns: [{\"w\":5,\"app\":\"Field\",\"st\":\"gone\",\"ev\":\"left\",\"why\":\"idle\"}]","turns":[{"w":5,"app":"Field","st":"gone","ev":"left","why":"idle"}]}"#;

/// One tool call as the host runs it: its replies' turns collected, then
/// put on its answer.
async fn tool(
    name: &str,
    args: serde_json::Value,
    control: &Control,
) -> Result<Output, ControlError> {
    let args = object(args);
    let session = Session {
        key: "k".into(),
        client: "test".into(),
        folder: "proj".into(),
    };
    let (outcome, turns) = TURNS
        .scope(std::cell::RefCell::default(), async {
            let outcome = run(
                name,
                &args,
                &session,
                control,
                Box::pin(std::future::pending()),
            )
            .await;
            (outcome, TURNS.with(std::cell::RefCell::<Turns>::take))
        })
        .await;
    with_turns(outcome, &turns)
}

fn times(text: &str) -> usize {
    text.matches(r#""ev":"left""#).count()
}

#[tokio::test]
async fn a_refused_turns_news_is_in_the_error_once() {
    let (control, _) = scripted(vec![("setDisposition", Err(REFUSED))]);
    let Err(error) = tool(
        "set_disposition",
        serde_json::json!({ "display_id": 7, "window_id": 5, "turn": "done" }),
        &control,
    )
    .await
    else {
        panic!("the refused turn is an error")
    };
    assert!(error.message.contains("display 9"), "{}", error.message);
    assert_eq!(times(&error.message), 1, "{}", error.message);
}

#[tokio::test]
async fn the_news_of_a_refused_trailing_turn_rides_on_the_tools_answer() {
    // The screenshot ran; the turn it said for window 5 was refused. Its
    // news, which the app sends once, still reaches the agent, once.
    let (control, _) = scripted(vec![
        ("screenshot", Ok(shot())),
        ("setDisposition", Err(REFUSED)),
    ]);
    let Ok(Output::Content(content)) = tool(
        "computer",
        serde_json::json!({ "display_id": 7, "action": "screenshot", "window_id": 5, "turn": "done" }),
        &control,
    )
    .await
    else {
        panic!("the screenshot is the answer")
    };
    let text: String = content
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(times(&text), 1, "{text}");
}

#[tokio::test]
async fn a_failed_follow_up_screenshot_says_its_news_once() {
    // The click ran and its screenshot failed with turn news: the answer
    // quotes the failure, and the news shows once, from what was collected.
    let (control, _) = scripted(vec![
        ("click", Ok(serde_json::json!({ "route": "background" }))),
        ("screenshot", Err(REFUSED)),
    ]);
    let Ok(Output::Content(content)) = tool(
        "computer",
        serde_json::json!({ "display_id": 7, "action": "left_click", "coordinate": [10, 10] }),
        &control,
    )
    .await
    else {
        panic!("the click ran")
    };
    let text: String = content
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("action ran"), "{text}");
    assert_eq!(times(&text), 1, "{text}");
}

#[tokio::test]
async fn an_errors_text_line_and_fields_both_reach_the_agent_once() {
    // A failed launch writes the held window's entry into its text; its
    // fields carry another window's news. The agent hears both, once each.
    const MIXED: &str = r#"{"code":"failed","message":"could not open the URL\nturns: [{\"w\":8,\"app\":\"Dia\",\"st\":\"held\",\"peer\":\"other\",\"purpose\":\"checkout\",\"eta\":30}]","turns":[{"w":5,"app":"Field","st":"gone","ev":"left","why":"idle"}]}"#;
    let (control, _) = scripted(vec![("setDisposition", Err(MIXED))]);
    let Err(error) = tool(
        "set_disposition",
        serde_json::json!({ "display_id": 7, "window_id": 5, "turn": "done" }),
        &control,
    )
    .await
    else {
        panic!("the failure is an error")
    };
    let m = &error.message;
    assert_eq!(times(m), 1, "{m}");
    assert_eq!(m.matches(r#""purpose":"checkout""#).count(), 1, "{m}");
    assert_eq!(m.matches("\nturns: ").count(), 1, "{m}");
}

#[tokio::test]
async fn one_windows_holder_from_the_text_and_news_from_the_fields_stay_together() {
    // The window left this session and another holds it: the text line
    // says who and why, the fields say it left. One entry keeps both.
    const SAME: &str = r#"{"code":"failed","message":"could not open the URL\nturns: [{\"w\":5,\"app\":\"Field\",\"st\":\"held\",\"peer\":\"other\",\"purpose\":\"checkout\",\"eta\":30}]","turns":[{"w":5,"app":"Field","st":"gone","ev":"left","why":"done"}]}"#;
    let (control, _) = scripted(vec![("setDisposition", Err(SAME))]);
    let Err(error) = tool(
        "set_disposition",
        serde_json::json!({ "display_id": 7, "window_id": 5, "turn": "done" }),
        &control,
    )
    .await
    else {
        panic!("the failure is an error")
    };
    let m = &error.message;
    assert_eq!(times(m), 1, "{m}");
    assert_eq!(m.matches(r#""purpose":"checkout""#).count(), 1, "{m}");
    assert_eq!(m.matches(r#""eta":30"#).count(), 1, "{m}");
    assert_eq!(m.matches(r#""w":5"#).count(), 1, "{m}");
    for kept in [r#""st":"held""#, r#""peer":"other""#, r#""why":"done""#] {
        assert_eq!(m.matches(kept).count(), 1, "{kept} in {m}");
    }
}
