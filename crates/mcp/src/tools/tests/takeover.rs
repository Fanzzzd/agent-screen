use super::{args, methods, scripted, shot};
use crate::tools::args::decode;
use crate::tools::takeover::{
    chat_control_output, describe_wait, request_control, resumed_output, wait_for_control,
};
use crate::tools::{Output, definitions};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

#[test]
fn a_help_request_says_how_the_user_answered() {
    let wait = |reply: Value| describe_wait(reply.as_object().unwrap());
    let note = |out: &Value| out["note"].as_str().unwrap().to_string();

    let go_on = wait(json!({ "resolution": "continue", "request": "help" }));
    assert_eq!(
        (go_on["control"].as_str(), go_on["answer"].as_str()),
        (Some("agent"), Some("continue"))
    );
    assert!(
        note(&go_on).contains("let you continue without taking over"),
        "{go_on}"
    );

    let words = "Use the work account,\nthen pick seat 12A ";
    let replied = wait(json!({ "resolution": "instructions", "request": "help", "text": words }));
    assert_eq!(replied["user_reply"], words, "the user's words, as typed");
    assert!(
        note(&replied).contains(&format!("\"{words}\"")),
        "{replied}"
    );
    assert!(note(&replied).contains("user's instruction"), "{replied}");

    let given = wait(json!({
        "resolution": "handedOver", "request": "help",
        "window": { "windowId": 31, "app": "Safari", "title": "United Sign In" }
    }));
    assert_eq!(given["window"]["window_id"], 31);
    assert!(
        note(&given).contains("their Safari window \"United Sign In\"")
            && note(&given).contains("on your display"),
        "{given}"
    );

    let took = wait(json!({ "resolution": "tookOver", "request": "help" }));
    assert!(
        note(&took).contains("took over and handed the display back"),
        "{took}"
    );
    // A Reply or Give the Takeover superseded still reaches the agent.
    let took_words = wait(json!({
        "resolution": "tookOver", "request": "help",
        "superseded": "instructions", "text": words
    }));
    assert_eq!(took_words["user_reply"], words);
    assert!(note(&took_words).contains("then took over"), "{took_words}");
    let took_window = wait(json!({
        "resolution": "tookOver", "request": "help", "superseded": "handedOver",
        "window": { "windowId": 31, "app": "Safari", "title": "United" }
    }));
    assert_eq!(took_window["window"]["window_id"], 31);
    assert!(
        note(&took_window).contains("Safari window"),
        "{took_window}"
    );

    // The agent's own withdrawal is never the user's hand-back.
    let withdrawn = wait(json!({ "resolution": "withdrawn", "request": "help" }));
    assert!(
        !note(&withdrawn).contains("You have control"),
        "{withdrawn}"
    );
    assert_eq!(withdrawn["withdrawn"], true);

    let open = wait(json!({ "resolution": "timedOut", "request": "help" }));
    assert!(
        note(&open).contains("hasn't answered your Help Request"),
        "{open}"
    );
    let closed = wait(json!({ "resolution": "closedByUser" }));
    assert!(note(&closed).contains("closed the display"), "{closed}");
    // An ended display says why, from an app that says (#326).
    let ended = wait(json!({ "resolution": "ended" }));
    assert_eq!(note(&ended), "The display has ended.");
    let why = wait(json!({
        "resolution": "ended",
        "endedReason": "end_display",
        "endedMessage": "display 4 has ended: this session ended it with end_display. Call create_display for a new one",
    }));
    assert!(
        note(&why).starts_with("display 4 has ended: this session ended it"),
        "{why}"
    );
    // In a Takeover the user is still at the display.
    let busy = wait(json!({ "resolution": "timedOut", "request": null }));
    assert!(note(&busy).contains("still operating"), "{busy}");
}

#[test]
fn a_timed_out_wait_says_when_the_user_has_gone_quiet() {
    let waiting = |idle: Value, request: Value| {
        json!({ "resolution": "timedOut", "request": request, "outcome": "timedOut", "userIdleSeconds": idle })
            .as_object()
            .unwrap()
            .clone()
    };
    // During a Takeover no Help Request is open, as in the passkey case.
    for helping in [false, true] {
        let request = if helping { json!("help") } else { Value::Null };
        let quiet = describe_wait(&waiting(json!(42), request));
        let note = quiet["note"].as_str().unwrap();
        assert!(
            note.contains("for 42 s")
                && note.contains("Continue")
                && note.contains("user_instruction")
                && !note.contains("still operating"),
            "{note}"
        );
        assert_eq!(quiet["userIdleSeconds"], 42);
        // An open Help Request's note keeps how to withdraw it.
        assert_eq!(note.contains("withdraw: true"), helping, "{note}");
    }
    let asked = waiting(json!(42), json!("control"));
    let note = describe_wait(&asked)["note"].as_str().unwrap().to_string();
    assert!(
        note.contains("request_control with withdraw: true") && note.contains("for 42 s"),
        "{note}"
    );
    let busy = describe_wait(&waiting(json!(3), json!("help")));
    assert!(!busy["note"].as_str().unwrap().contains("touched"));
    assert_eq!(busy["userIdleSeconds"], 3);
    let none = describe_wait(&waiting(Value::Null, json!("help")));
    assert!(none.get("userIdleSeconds").is_none());
}

#[test]
fn a_done_signal_says_check_then_resume() {
    let reply = json!({ "resolution": "userMayBeDone", "request": "help", "outcome": "timedOut", "signal": "viewerClosed", "signalReason": "the user collapsed the Viewer", "userIdleSeconds": 40 })
        .as_object()
        .unwrap()
        .clone();
    let out = describe_wait(&reply);
    assert_eq!(out["state"], "user_may_be_done");
    assert_eq!(out["control"], "user");
    assert_eq!(out["signal"], "viewerClosed");
    let note = out["note"].as_str().unwrap();
    assert!(
        note.contains("collapsed the Viewer")
            && note.contains("resume")
            && note.contains("Never resume on a guess")
            && !note.contains("for 40 s"),
        "{note}"
    );
}

#[test]
fn resume_outputs_say_what_happened() {
    let obj = |v: Value| v.as_object().unwrap().clone();
    let done = resumed_output(&obj(json!({ "resumed": true, "signal": "idle" })));
    assert_eq!(done["control"], "agent");
    assert_eq!(done["resumed"], true);
    assert!(done["note"].as_str().unwrap().contains("Take Over"));
    let busy = resumed_output(&obj(
        json!({ "resumed": false, "refused": "recentInput", "inputSecondsAgo": 1.2 }),
    ));
    assert_eq!(busy["control"], "user");
    assert_eq!(busy["refused"], "recent_input");
    assert!(busy["note"].as_str().unwrap().contains("1 s ago"));
    let had = resumed_output(&obj(
        json!({ "resumed": false, "refused": "notInTakeover" }),
    ));
    assert_eq!(had["control"], "agent");
    let tools = definitions();
    let control = tools
        .iter()
        .find(|t| t["name"] == "request_control")
        .unwrap();
    assert_eq!(
        control["inputSchema"]["properties"]["resume"]["type"],
        "string"
    );
}

#[test]
fn chat_control_says_who_has_control_and_that_nothing_was_checked() {
    let reply = |changed: bool| args(json!({ "changed": changed }));
    let back = chat_control_output(&reply(true), "agent");
    assert_eq!(back["control"], "agent");
    assert_eq!(back["handedBack"], "chat");
    assert!(back["note"].as_str().unwrap().contains("didn't check"));
    let already = chat_control_output(&reply(false), "agent");
    assert_eq!(already["control"], "agent");
    assert!(already.get("handedBack").is_none());
    let paused = chat_control_output(&reply(true), "user");
    assert_eq!(paused["control"], "user");
    assert_eq!(paused["paused"], true);
    assert!(
        paused["note"]
            .as_str()
            .unwrap()
            .contains("window access is paused")
    );
}

#[test]
fn chat_paths_are_only_for_the_users_explicit_words() {
    let tools = definitions();
    let find = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap().clone();
    let control = find("request_control");
    assert_eq!(
        control["inputSchema"]["properties"]["control"]["enum"],
        json!(["agent", "user"])
    );
    let description = control["description"].as_str().unwrap();
    assert!(
        description.contains("never on your own judgment"),
        "{description}"
    );
    assert!(
        description.contains("One request per display"),
        "{description}"
    );
    assert_eq!(control["inputSchema"]["required"], json!(["display_id"]));
    let help = find("request_help");
    let description = help["description"].as_str().unwrap();
    assert!(
        description.contains("only for an explicit answer the user gave in this chat"),
        "{description}"
    );
    let place = find("place_window");
    assert_eq!(
        place["inputSchema"]["properties"]["user_instruction"]["type"],
        "string"
    );
    let access = find("window_access");
    assert_eq!(
        access["inputSchema"]["properties"]["action"]["enum"],
        json!(["grant", "revoke", "return", "status"])
    );
    let text = access["description"].as_str().unwrap();
    assert!(text.contains("can't check them"), "{text}");
    assert!(text.contains("pauses on a display while the"), "{text}");
    assert!(text.contains("display_id only"), "{text}");
}

fn may_be_done(id: u64) -> Value {
    json!({
        "resolution": "userMayBeDone",
        "request": "help",
        "outcome": "timedOut",
        "signal": "viewerClosed",
        "signalId": id,
        "signalReason": "the user collapsed the Viewer"
    })
}

/// GH#352 reviews 1 and 3: the wait is one call. The app looks and
/// rechecks the signal inside its own wait, so the MCP server takes no
/// screenshot, rechecks nothing and waits no second time.
#[tokio::test]
async fn a_done_signal_comes_from_one_call_with_its_id_and_screenshot() {
    let mut reply = may_be_done(3);
    reply["screenshot"] = shot();
    let (control, called) = scripted(vec![
        ("waitForControl", Ok(reply)),
        ("screenshot", Ok(shot())),
        ("waitForControl", Ok(may_be_done(4))),
    ]);
    let (out, image) = wait_for_control(&control, 7, Some(20.0), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out["state"], "user_may_be_done");
    assert_eq!(out["signal_id"], 3);
    assert_eq!(image.unwrap()["type"], "image");
    assert_eq!(methods(&called), ["waitForControl"]);
}

#[tokio::test]
async fn a_done_signal_without_a_screenshot_still_tells_the_news() {
    let (control, called) = scripted(vec![("waitForControl", Ok(may_be_done(3)))]);
    let (out, image) = wait_for_control(&control, 7, Some(20.0), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out["state"], "user_may_be_done");
    assert!(image.is_none());
    assert_eq!(methods(&called), ["waitForControl"]);
}

/// GH#352 review 5: the display ended while the app's wait looked;
/// the wait keeps that outcome and never says the user can resume.
#[tokio::test]
async fn a_display_that_ends_during_the_wait_is_not_user_may_be_done() {
    let (control, _) = scripted(vec![("waitForControl", Err("display 7 ended"))]);
    let error = wait_for_control(&control, 7, Some(20.0), &CancellationToken::new())
        .await
        .expect_err("the display's end, not user_may_be_done");
    assert!(error.to_string().contains("ended"), "{error}");
}

/// GH#352 review 3, finding 3: the user's Keep during the look is the
/// wait's answer, and no screenshot of another answer rides along.
#[tokio::test]
async fn a_keep_is_the_waits_answer_and_carries_no_screenshot() {
    let mut kept = json!({ "resolution": "kept", "request": "control", "outcome": "kept" });
    kept["screenshot"] = shot();
    let (control, _) = scripted(vec![("waitForControl", Ok(kept))]);
    let (out, image) = wait_for_control(&control, 7, Some(20.0), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(out["control"], "user");
    assert_eq!(out["kept"], true);
    assert!(image.is_none());
}

/// GH#352 review 3, finding 4: a refused resume, whatever the reason,
/// asks the user nothing: no Control Request, no wait.
#[tokio::test]
async fn a_refused_resume_asks_the_user_nothing() {
    for (refused, said) in [
        ("kept", "Don't ask again"),
        ("noSignal", "nobody was asked"),
        ("stale", "wait_for_control"),
        ("somethingNew", "wait_for_control"),
    ] {
        let (control, called) = scripted(vec![
            (
                "requestControl",
                Ok(json!({ "resumed": false, "refused": refused })),
            ),
            ("requestControl", Ok(json!({ "requested": true }))),
            ("waitForControl", Ok(may_be_done(9))),
        ]);
        let args = json!({ "display_id": 7, "resume": "The inbox shows.", "signal_id": 3 });
        let Output::Object(out) = request_control(
            decode(args.as_object().unwrap()).unwrap(),
            &control,
            &CancellationToken::new(),
        )
        .await
        .unwrap() else {
            panic!("an object");
        };
        assert_eq!(out["control"], "user", "{out}");
        assert_eq!(out["resumed"], false);
        assert!(out["note"].as_str().unwrap().contains(said), "{out}");
        assert_eq!(methods(&called), ["requestControl"], "{refused}");
    }
}

#[tokio::test]
async fn resume_never_falls_through_to_wait_for_control() {
    let (control, called) = scripted(vec![(
        "requestControl",
        Ok(json!({ "resumed": false, "refused": "notInTakeover" })),
    )]);
    let args = json!({ "display_id": 7, "resume": "The inbox shows.", "signal_id": 3 });
    let Output::Object(out) = request_control(
        decode(args.as_object().unwrap()).unwrap(),
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap() else {
        panic!("an object");
    };
    assert_eq!(out["control"], "agent", "{out}");
    assert_eq!(out["resumed"], false);
    assert_eq!(methods(&called), ["requestControl"]);
}

#[tokio::test]
async fn request_control_rejects_mixing_user_instruction_with_resume() {
    let (control, called) = scripted(vec![]);
    let args = json!({
        "display_id": 7,
        "user_instruction": "go ahead",
        "resume": "The inbox shows.",
        "signal_id": 3
    });
    let Err(err) = request_control(
        decode(args.as_object().unwrap()).unwrap(),
        &control,
        &CancellationToken::new(),
    )
    .await
    else {
        panic!("mixed user_instruction + resume must fail");
    };
    assert!(
        err.to_string().contains("user_instruction"),
        "unexpected error: {err}"
    );
    assert!(called.lock().is_empty());
}
