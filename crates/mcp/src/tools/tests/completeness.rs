use super::super::args::decode;
use super::super::elements::{WindowState, act_on_element, get_window_state};
use super::{ScriptStep, args, call, first_text, methods, scripted, session, shot, wait_output};
use crate::control::{Control, Object};
use crate::protocol::{ControlMethod, DisplayOnlyRequest};
use crate::tools::Output;
use agent_screen_model::tree::{Scope, TreeSnapshot, TruncationReasons};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn check_text(text: &str, expected: &[&str], absent: &[&str]) {
    for needle in expected {
        assert!(text.contains(needle), "missing {needle} in {text}");
    }
    for needle in absent {
        assert!(!text.contains(needle), "unexpected {needle} in {text}");
    }
}

#[test]
fn truncated_snapshots_suppress_unprovable_deletions_and_additions() {
    let send = "[0] button \"Send\"";
    let disabled = "[0] button \"Send\" disabled";
    let complete =
        |button: &str| TreeSnapshot::complete(format!("{button}\n[1] textfield value=\"hi\""));
    let partial = TreeSnapshot::truncated(disabled, TruncationReasons::NODE_CAP);
    let change = |before, snapshot| {
        let view = WindowState {
            window: 5,
            root: None,
            depth_limited: false,
            header: "Window 5: Mail".into(),
            strayed: String::new(),
            snapshot,
            before: Some(before),
            image: Some(shot()),
        };
        first_text(&view.changes(None)).to_owned()
    };
    let edit = "~ [0] button \"Send\" disabled";
    check_text(
        &change(complete(send), partial),
        &[edit, "element budget", "deletions omitted while truncated"],
        &["- [1]"],
    );
    let same = TreeSnapshot::truncated(send, TruncationReasons::PARTIAL_READ);
    check_text(
        &change(complete(send), same),
        &["No visited elements", "partial read error"],
        &["- [1]"],
    );
    let prior = TreeSnapshot::truncated(send, TruncationReasons::NODE_CAP);
    check_text(
        &change(prior, complete(disabled)),
        &[
            edit,
            "Previous baseline was truncated",
            "additions omitted because baseline was truncated",
        ],
        &["+ [1]"],
    );
}

#[test]
fn wait_output_qualifies_truncated_timeouts_and_sanitizes_legacy_deletions() {
    let partial = wait_output(
        None,
        json!({
            "outcome":"timedOut","elements":20,"truncated":true,
            "truncationReasons":["time_budget","partial_read"]
        }),
    );
    check_text(
        &partial,
        &[
            "time budget, partial read error",
            "No observed changes in visited elements",
        ],
        &["Nothing changed"],
    );
    let legacy = |outcome, changes| {
        wait_output(
            None,
            json!({
                "outcome":outcome,"changes":changes,"elements":15,"fired":["changed"],
                "truncated":true,"treeTruncated":true
            }),
        )
    };
    let fired = legacy("fired", "+ [9] button \"New\"\n- [2] button \"BeyondCut\"");
    check_text(
        &fired,
        &["+ [9] button \"New\"", "deletions omitted while truncated"],
        &["- [2]", "- gone"],
    );
    let timeout = legacy("timedOut", "- [2] button \"BeyondCut\"");
    check_text(
        &timeout,
        &["No observed changes in visited elements"],
        &["- [2]"],
    );
}

async fn action(control: &Control, options: Value) -> Vec<Value> {
    let mut request = args(json!({"display_id":7,"window_id":8,"element":1,"action":"press"}));
    request.extend(args(options));
    let Ok(Output::Content(blocks)) = call("act_on_element", &request, control).await else {
        panic!("expected feedback")
    };
    blocks
}

async fn inspect(control: &Control, image: bool) -> Result<Output, crate::control::ControlError> {
    let request = args(json!({"display_id":7,"window_id":8,"image":image}));
    call("get_window_state", &request, control).await
}

fn assert_baseline(control: &Control, tree: &str) {
    assert_eq!(
        control.last_tree(7, 8, Scope::default()),
        Some(TreeSnapshot::complete(tree))
    );
}

fn window(tree: &str) -> ScriptStep {
    let mut reply = shot();
    reply["tree"] = json!(tree);
    reply["elements"] = json!(tree.lines().count());
    ("windowState", Ok(reply))
}

#[tokio::test]
async fn wait_summary_cannot_hide_numbers_never_sent_to_the_model() {
    let tree = "[1] button Open\n[2] button Save";
    let timeout = (
        "waitForChange",
        Ok(json!({"outcome":"timedOut","elements":2,
        "baselineFromAgent":false,"tree":tree,"changes":null})),
    );
    let (control, calls) = scripted(vec![
        timeout.clone(),
        timeout,
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        window(tree),
    ]);
    for _ in 0..2 {
        let wait = args(json!({"display_id":7,"window_id":8}));
        let Ok(Output::Content(summary)) = call("wait_for_change", &wait, &control).await else {
            panic!()
        };
        assert!(!first_text(&summary).contains("[2]"));
    }
    assert_eq!(calls.lock()[1].1["baseline"], tree);
    assert!(first_text(&action(&control, json!({})).await).contains("[2] button Save"));
}

#[tokio::test]
async fn recovery_does_not_hide_numbers_an_explicit_diff_omitted() {
    let tree = "[1] button Open\n[2] button Save";
    let press = ("elementAction", Ok(json!({})));
    let settle = ("settle", Ok(json!({})));
    let (control, _) = scripted(vec![
        (
            "windowState",
            Ok(json!({"tree":"[1] button Open","truncated":true})),
        ),
        press.clone(),
        settle.clone(),
        window(tree),
        press,
        settle,
        window(tree),
    ]);
    inspect(&control, false).await.unwrap();
    let diff = action(&control, json!({"result":"changes"})).await;
    assert!(!first_text(&diff).contains("[2]"));
    assert!(first_text(&action(&control, json!({})).await).contains("[2] button Save"));
}

#[tokio::test]
async fn a_window_picture_without_controls_shows_its_app_note_once() {
    let mut image = shot();
    image["treeError"] = json!("window unavailable to Accessibility");
    image["appNote"] = json!({"bundleId":"test.editor","note":"Use Tab"});
    let (control, _) = scripted(vec![("windowState", Ok(image)); 2]);
    for first in [true, false] {
        let Output::Content(reply) = inspect(&control, true).await.unwrap() else {
            panic!()
        };
        assert_eq!(first_text(&reply).contains("Use Tab"), first);
        assert_eq!(reply.last().unwrap()["type"], "image");
    }
}

#[tokio::test]
async fn an_unreadable_window_or_root_is_not_closed() {
    for (options, calls) in [(json!({"root":1}), 3), (json!({}), 4)] {
        let (control, seen) = scripted(vec![
            ("elementAction", Ok(json!({}))),
            ("settle", Ok(json!({}))),
            ("windowState", Err("not_found|unavailable to UI Automation")),
            ("listWindows", Ok(json!({"windows":[{"windowId":8}]}))),
        ]);
        let content = action(&control, options).await;
        assert!(first_text(&content).contains("unavailable to UI Automation"));
        assert_eq!(seen.lock().len(), calls);
    }
}

#[tokio::test]
async fn a_closed_window_picture_reuses_the_settle_before_the_read() {
    let (control, calls) = scripted(vec![
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        (
            "windowState",
            Err("not_found|no window 8 on display 7; see list_windows"),
        ),
        ("listWindows", Ok(json!({"windows":[]}))),
        ("screenshot", Ok(shot())),
    ]);
    assert_eq!(
        action(&control, json!({})).await.last().unwrap()["type"],
        "image"
    );
    assert_eq!(
        methods(&calls),
        [
            "elementAction",
            "settle",
            "windowState",
            "listWindows",
            "screenshot"
        ]
    );
    assert_ne!(calls.lock().last().unwrap().1["settle"], true);
}

#[tokio::test]
async fn a_reported_popup_uses_display_coordinates_unless_images_are_disabled() {
    let (control, calls) = scripted(vec![
        ("elementAction", Ok(json!({"menuOpened":true}))),
        window("[1] button More"),
        ("screenshot", Ok(shot())),
        ("elementAction", Ok(json!({"popup":{"windowId":9}}))),
        window("[1] button More"),
        ("screenshot", Ok(shot())),
        ("elementAction", Ok(json!({"menuOpened":true}))),
        ("settle", Ok(json!({}))),
        window("[1] button More"),
    ]);
    for options in [json!({"action":"show_menu"}), json!({"action":"press"})] {
        let result = action(&control, options).await;
        assert_eq!(result.last().unwrap()["type"], "image");
    }
    let result = action(&control, json!({"action":"show_menu","image":false})).await;
    assert_eq!(result.len(), 1);
    let calls = calls.lock();
    assert_eq!(calls.len(), 9);
    assert_eq!(calls[1].1["image"], false);
    assert_eq!(calls[4].1["image"], false);
}

#[tokio::test]
async fn real_right_click_keeps_menu_on_tree_timeout_only_while_authorized() {
    for (error, picture) in [
        (
            "tree_unavailable|the app did not answer Accessibility in time",
            true,
        ),
        ("failed|the window changed during the read", false),
        ("forbidden|Protected App", false),
        ("blocked|access revoked", false),
        ("ended|display ended", false),
        ("takeover|user took control", false),
    ] {
        for route in ["real_input", "send_input"] {
            let (control, calls) = scripted(vec![
                ("elementAction", Ok(json!({ "route": route }))),
                ("windowState", Err(error)),
                ("screenshot", Ok(shot())),
            ]);
            let result = action(&control, json!({"action":"right_click"})).await;
            assert_eq!(
                result.last().unwrap()["type"] == "image",
                picture,
                "{route}: {error}"
            );
            assert_eq!(calls.lock().len(), if picture { 3 } else { 2 });
        }
    }
    // A platform that answers without the tree costs the menu's picture nothing either.
    let (control, _) = scripted(vec![
        ("elementAction", Ok(json!({"menuOpened":true}))),
        (
            "windowState",
            Ok(json!({"treeError":"the window did not answer AT-SPI2"})),
        ),
        ("screenshot", Ok(shot())),
    ]);
    let result = action(&control, json!({"action":"press"})).await;
    assert!(first_text(&result).starts_with("Tree unavailable: "));
    assert_eq!(result.last().unwrap()["type"], "image");
}

#[tokio::test]
async fn image_survives_a_tree_timeout_without_repeating_input_or_replacing_the_tree() {
    let mut image = shot();
    image["treeError"] = json!("window unavailable to Accessibility");
    let (control, calls) = scripted(vec![
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("windowState", Ok(image)),
    ]);
    let baseline = TreeSnapshot::complete("[1] button Open");
    control.record_tree(7, 8, Scope::default(), baseline.clone());
    let content = action(&control, json!({})).await;
    assert_eq!(content.last().unwrap()["type"], "image");
    assert!(first_text(&content).contains("unavailable"));
    assert_eq!(control.last_tree(7, 8, Scope::default()), Some(baseline));
    assert_eq!(calls.lock().len(), 3);
}

#[tokio::test]
async fn an_answers_tree_counts_as_seen_only_once_nothing_can_cancel_it() {
    let (control, _) = scripted(vec![
        window("[1] button A"),
        window("[1] button B"),
        window("[1] button A"),
        window("[1] button B"),
    ]);
    let read = || {
        let request = args(json!({"display_id":7,"window_id":8}));
        let params = decode(&request).unwrap();
        let (control, session) = (&control, session());
        async move {
            let (_, seen) = get_window_state(params, &session, control, &CancellationToken::new())
                .await
                .unwrap();
            seen.unwrap().seen
        }
    };
    let seen = read().await;
    assert_eq!(control.last_tree(7, 8, Scope::default()), None);
    control.saw(seen);
    assert_baseline(&control, "[1] button A");
    // A tree read before the display ended does not come back.
    let late = read().await;
    control.invalidate_display_trees(7);
    control.saw(late);
    assert_eq!(control.last_tree(7, 8, Scope::default()), None);
    // Nor does the agent keep an older baseline than the answer it was given.
    control.saw(read().await);
    let late = read().await;
    control.invalidate_window_trees(7, 9);
    control.saw(late);
    assert_eq!(control.last_tree(7, 8, Scope::default()), None);
}

#[tokio::test]
async fn an_answer_builds_on_what_another_call_delivered_meanwhile() {
    let (a, b) = ("[1] button A", "[1] button B");
    let (control, _) = scripted(vec![
        window(a),
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        window(a),
        window(b),
    ]);
    inspect(&control, false).await.unwrap();
    let press = decode(&args(
        json!({"display_id":7,"window_id":8,"element":1,"action":"press"}),
    ))
    .unwrap();
    let (mut slow, pending) = act_on_element(press, None, &control, &CancellationToken::new())
        .await
        .unwrap();
    inspect(&control, false).await.unwrap();
    pending.unwrap().finish(&control, &mut slow);
    let Output::Content(slow) = slow else {
        panic!("expected feedback")
    };
    assert!(first_text(&slow).contains(a), "{slow:?}");
}

#[tokio::test]
async fn feedback_defaults_to_changes_and_an_image_with_per_call_overrides() {
    let tree = "[1] group A\n  [2] button More\n[3] group B";
    let edit = "[1] group A\n  [2] button Open\n[3] group B";
    let moved = "[1] group A\n[3] group B\n  [2] button Open";
    let press_tree = |tree| {
        vec![
            ("elementAction", Ok(json!({}))),
            ("settle", Ok(json!({}))),
            window(tree),
        ]
    };
    let image_only = vec![("elementAction", Ok(json!({}))), ("screenshot", Ok(shot()))];
    let (control, calls) = scripted(
        [
            press_tree(tree),
            press_tree(tree),
            image_only,
            press_tree(edit),
            press_tree(moved),
            press_tree(moved),
        ]
        .concat(),
    );
    let press = |options| action(&control, options);
    let first = press(json!({})).await;
    assert!(first_text(&first).ends_with(tree));
    assert_eq!(first[1]["type"], "image");
    let same = press(json!({})).await;
    assert!(!first_text(&same).contains("[2]"), "{same:?}");
    assert_eq!(same[1]["type"], "image");
    let image = press(json!({"result":"none", "image":true})).await;
    assert_eq!(image[1]["type"], "image");
    assert_eq!(calls.lock()[7].0, "screenshot");
    let changed = press(json!({})).await;
    assert!(first_text(&changed).contains("~ [2] button Open"));
    assert!(!first_text(&changed).contains("group A"));
    assert_eq!(changed[1]["type"], "image");
    let reordered = press(json!({})).await;
    assert!(first_text(&reordered).ends_with(moved));
    let full = press(json!({"result":"state", "image":false})).await;
    assert!(first_text(&full).ends_with(moved));
    assert_eq!(full.len(), 1);
    assert_eq!(calls.lock().last().unwrap().1["image"], false);
}

#[tokio::test]
async fn act_on_element_none_skips_tree_read_and_preserves_baselines() {
    let initial = "[1] button \"Save\"\n[2] statictext \"Draft\"";
    let updated = "[1] button \"Save\"\n[2] statictext \"Saved\"";
    let (control, calls) = scripted(vec![
        window(initial),
        ("elementAction", Ok(json!({ "note": "pressed it" }))),
        (
            "settle",
            Ok(json!({
                "strayed": [{ "app": "Notes", "windowId": 41, "placeable": true }],
                "popupNote": "The app closed its menu while in the background."
            })),
        ),
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        window(updated),
    ]);
    let Output::Content(seed_content) = inspect(&control, false).await.unwrap() else {
        panic!("expected content")
    };
    assert_eq!(seed_content.len(), 1);
    assert_baseline(&control, initial);

    let none_content = action(&control, json!({"result":"none"})).await;
    assert_eq!(none_content.len(), 2);
    assert_eq!(none_content[0]["text"], "pressed it");
    let done_line = none_content[1]["text"].as_str().unwrap();
    assert!(
        done_line.starts_with("Done.")
            && done_line.contains("41")
            && done_line.contains("The app closed its menu while in the background."),
        "{done_line}"
    );
    assert_eq!(
        control.last_tree(7, 8, Scope::default()),
        Some(TreeSnapshot::complete(initial)),
        "result: \"none\" must leave TreeBaselines untouched"
    );

    let diff_content = action(&control, json!({"result":"changes"})).await;
    assert_eq!(
        diff_content.len(),
        1,
        "result: \"changes\" must omit image even if daemon returned bytes"
    );
    assert!(
        first_text(&diff_content).contains("~ [2] statictext \"Saved\""),
        "{diff_content:?}"
    );

    let log = calls.lock();
    let methods: Vec<&str> = log.iter().map(|(m, _)| m.as_str()).collect();
    assert_eq!(
        methods,
        [
            "windowState",
            "elementAction",
            "settle",
            "elementAction",
            "settle",
            "windowState",
        ]
    );
    assert_eq!(log[2].1["news"], json!(true));
    assert_eq!(log[5].1["image"], json!(false));
}

#[tokio::test]
async fn changes_after_the_window_closed_lists_the_others_without_a_picture() {
    let (control, calls) = scripted(vec![
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("windowState", Err("not_found|window 8 is gone")),
        ("listWindows", Ok(json!({ "windows": [] }))),
    ]);
    let content = action(&control, json!({"result":"changes"})).await;
    assert_eq!(content.len(), 1);
    assert!(first_text(&content).contains("Window 8 is no longer listed"));
    assert_eq!(calls.lock().len(), 4);
}

#[tokio::test]
async fn a_picture_outlasts_the_subtree_its_action_removed() {
    let (control, calls) = scripted(vec![
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        (
            "windowState",
            Err("tree_unavailable|the root element is gone"),
        ),
        ("screenshot", Ok(shot())),
    ]);
    let content = action(&control, json!({"root":1})).await;
    assert!(first_text(&content).contains("the root element is gone"));
    assert_eq!(content.last().unwrap()["type"], "image");
    assert_eq!(calls.lock().len(), 4);
}

#[tokio::test]
async fn window_state_missing_or_non_string_tree_preserves_baseline_and_does_not_diff_deleted() {
    let initial = "[1] button \"Save\"\n[2] statictext \"Draft\"";
    let (control, calls) = scripted(vec![
        window(initial),
        (
            "windowState",
            Ok(json!({ "elements": 0, "truncated": false })),
        ),
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        (
            "windowState",
            Ok(json!({ "tree": 42, "elements": 0, "truncated": false })),
        ),
    ]);
    inspect(&control, false).await.unwrap();
    assert_baseline(&control, initial);

    let Err(err) = inspect(&control, false).await else {
        panic!("expected missing-tree error");
    };
    assert!(err.message.contains("missing a string tree"), "{err}");
    assert_baseline(&control, initial);

    let content = action(&control, json!({"result":"changes"})).await;
    let body = first_text(&content);
    assert!(body.contains("missing a string tree"), "{body}");
    assert!(!body.contains("- [1]"), "{body}");
    assert_baseline(&control, initial);
    let methods: Vec<String> = methods(&calls);
    assert_eq!(
        methods,
        [
            "windowState",
            "windowState",
            "elementAction",
            "settle",
            "windowState"
        ]
    );
}

#[tokio::test]
async fn scripted_app_logs_and_rejects_unexpected_calls() {
    let (control, calls) = scripted(vec![("settle", Ok(json!({})))]);
    let err = control
        .call_cancellable(
            ControlMethod::Screenshot,
            &DisplayOnlyRequest { display_id: 7 },
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(
        err.message
            .contains("unexpected control call screenshot (expected settle)"),
        "{err}"
    );
    let methods: Vec<String> = methods(&calls);
    assert_eq!(methods, ["screenshot"]);
}

#[tokio::test]
async fn real_input_right_click_forwards_display_screenshot_news() {
    let (control, calls) = scripted(vec![
        ("elementAction", Ok(json!({ "route": "real_input" }))),
        ("windowState", Err("not_found|window 8 is gone")),
        ("listWindows", Ok(json!({ "windows": [] }))),
        (
            "screenshot",
            Ok(json!({
                "data": shot()["data"],
                "mimeType": shot()["mimeType"],
                "strayed": [{ "app": "Notes", "windowId": 52, "placeable": true }],
                "popupNote": "Context menu closed immediately."
            })),
        ),
    ]);
    let content = action(
        &control,
        json!({
            "action":"right_click","real_input":true,"result":"changes"
        }),
    )
    .await;
    let caption = content[1]["text"].as_str().unwrap();
    assert!(
        caption.contains("Screenshot of display 7.")
            && caption.contains("52")
            && caption.contains("Context menu closed immediately."),
        "{caption}"
    );
    assert_eq!(content[2]["type"], "image");
    let methods: Vec<String> = methods(&calls);
    assert_eq!(
        methods,
        ["elementAction", "windowState", "listWindows", "screenshot"]
    );
}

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
async fn known_steps_run_in_one_call_with_one_picture_and_keep_their_notes() {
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
async fn known_steps_may_wait_and_still_end_with_a_picture() {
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
    assert_eq!(methods(&calls), ["click", "settle", "screenshot"]);
    assert_eq!(content.last().unwrap()["type"], "image");
}

#[tokio::test]
async fn known_steps_stop_at_the_first_that_fails_and_say_what_ran() {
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
