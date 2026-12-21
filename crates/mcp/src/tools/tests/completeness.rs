use super::super::args::decode;
use super::super::elements::{WindowState, act_on_element, get_window_state, wait_output};
use super::{args, scripted, shot};
use crate::control::Control;
use crate::session::Session;
use crate::tools::Output;
use agent_screen_model::tree::{Scope, TreeSnapshot, TruncationReasons};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn state(before: Option<TreeSnapshot>, snapshot: TreeSnapshot) -> WindowState {
    WindowState {
        window: 5,
        root: None,
        depth_limited: false,
        header: "Window 5: Mail 10 elements.".into(),
        strayed: String::new(),
        snapshot,
        before,
        image: Some(json!({ "type": "image", "data": "AAAA" })),
        app_note: None,
    }
}

fn first_text(content: &[Value]) -> &str {
    content[0]["text"].as_str().unwrap()
}

#[test]
fn truncated_snapshots_suppress_unprovable_deletions_and_additions() {
    let before = "[0] button \"Send\"\n[1] textfield value=\"hi\"";
    let after = "[0] button \"Send\" disabled\n[1] textfield value=\"hi\"";

    // Complete -> Truncated emits edits without bogus `-` deletions.
    let partial = state(
        Some(TreeSnapshot::complete(before)),
        TreeSnapshot::truncated("[0] button \"Send\" disabled", TruncationReasons::NODE_CAP),
    );
    let partial_out = partial.changes(None);
    let partial_text = first_text(&partial_out);
    assert!(
        partial_text.contains("~ [0] button \"Send\" disabled"),
        "{partial_text}"
    );
    assert!(!partial_text.contains("- [1]"), "{partial_text}");
    assert!(partial_text.contains("element budget"), "{partial_text}");
    assert!(
        partial_text.contains("deletions omitted while truncated"),
        "{partial_text}"
    );

    // Complete -> Truncated with no edits in visited portion reports no visited changes.
    let partial_same = state(
        Some(TreeSnapshot::complete(before)),
        TreeSnapshot::truncated("[0] button \"Send\"", TruncationReasons::PARTIAL_READ),
    );
    let same_out = partial_same.changes(None);
    let same_text = first_text(&same_out);
    assert!(same_text.contains("No visited elements"), "{same_text}");
    assert!(same_text.contains("partial read error"), "{same_text}");
    assert!(!same_text.contains("- [1]"), "{same_text}");

    // Truncated -> Complete suppresses unprovable `+` additions and annotates baseline status.
    let recovery = state(
        Some(TreeSnapshot::truncated(
            "[0] button \"Send\"",
            TruncationReasons::NODE_CAP,
        )),
        TreeSnapshot::complete(after),
    );
    let rec_out = recovery.changes(None);
    let rec_text = first_text(&rec_out);
    assert!(
        rec_text.contains("~ [0] button \"Send\" disabled"),
        "{rec_text}"
    );
    assert!(!rec_text.contains("+ [1]"), "{rec_text}");
    assert!(
        rec_text.contains("Previous baseline was truncated"),
        "{rec_text}"
    );
    assert!(
        rec_text.contains("additions omitted because baseline was truncated"),
        "{rec_text}"
    );
}

#[test]
fn wait_output_qualifies_truncated_timeouts_and_sanitizes_legacy_deletions() {
    let reply = |v: Value| v.as_object().unwrap().clone();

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
        partial_wait.contains("No observed changes in visited elements")
            && !partial_wait.contains("Nothing changed"),
        "{partial_wait}"
    );

    // Legacy daemon fired reply with bogus `-` deletion on a truncated final tree.
    let legacy_partial = wait_output(
        3,
        5,
        None,
        &reply(json!({
            "outcome": "fired",
            "fired": ["changed"],
            "changes": "+ [9] button \"New\"\n- [2] button \"BeyondCut\"",
            "truncated": true,
            "treeTruncated": true
        })),
    );
    assert!(
        legacy_partial.contains("+ [9] button \"New\""),
        "{legacy_partial}"
    );
    assert!(!legacy_partial.contains("- [2]"), "{legacy_partial}");
    assert!(
        legacy_partial.contains("deletions omitted while truncated")
            && !legacy_partial.contains("- gone"),
        "{legacy_partial}"
    );

    // Legacy daemon timed-out reply containing ONLY bogus `-` lines becomes no observed changes.
    let legacy_timeout = wait_output(
        3,
        5,
        None,
        &reply(json!({
            "outcome": "timedOut",
            "elements": 15,
            "changes": "- [2] button \"BeyondCut\"",
            "truncated": true,
            "treeTruncated": true
        })),
    );
    assert!(!legacy_timeout.contains("- [2]"), "{legacy_timeout}");
    assert!(
        legacy_timeout.contains("No observed changes in visited elements"),
        "{legacy_timeout}"
    );
}

type ScriptReply = Result<Value, (&'static str, &'static str)>;
type ScriptStep = (&'static str, ScriptReply);
type RecordedCalls = std::sync::Arc<parking_lot::Mutex<Vec<(String, Value)>>>;

fn recording_script(script: Vec<ScriptStep>) -> (Control, RecordedCalls) {
    use std::collections::VecDeque;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let queue = std::sync::Arc::new(parking_lot::Mutex::new(
        script.into_iter().collect::<VecDeque<_>>(),
    ));
    let log = seen.clone();
    let link = crate::control::AppLink::InProcess(std::sync::Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (mut app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let (log, queue) = (log.clone(), queue.clone());
        tokio::spawn(async move {
            let mut lines = BufReader::new(app_reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                let params = request["params"].clone();
                let next = {
                    let mut q = queue.lock();
                    match q.front() {
                        Some((m, _)) if *m == method => q.pop_front().map(|(_, r)| r),
                        _ => None,
                    }
                };
                let reply = match next {
                    Some(Ok(result)) => {
                        log.lock().push((method, params));
                        json!({ "id": request["id"], "result": result })
                    }
                    Some(Err((code, message))) => {
                        log.lock().push((method, params));
                        json!({ "id": request["id"], "error": { "code": code, "message": message } })
                    }
                    None => json!({ "id": request["id"], "result": {} }),
                };
                app_writes
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        (
            Box::new(host_reads) as crate::endpoint::Reader,
            Box::new(host_writes) as crate::endpoint::Writer,
        )
    }));
    (Control::new(link, std::sync::Arc::default()), seen)
}

#[tokio::test]
async fn act_on_element_none_skips_tree_read_and_preserves_baselines() {
    let initial = "[1] button \"Save\"\n[2] statictext \"Draft\"";
    let updated = "[1] button \"Save\"\n[2] statictext \"Saved\"";
    let (control, calls) = recording_script(vec![
        (
            "windowState",
            Ok(json!({ "tree": initial, "elements": 2, "truncated": false })),
        ),
        ("elementAction", Ok(json!({ "note": "pressed it" }))),
        (
            "settle",
            Ok(json!({ "strayed": [{ "app": "Notes", "windowId": 41, "placeable": true }] })),
        ),
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        (
            "windowState",
            Ok(json!({
                "tree": updated,
                "elements": 2,
                "truncated": false,
                "data": "AAAA",
                "mimeType": "image/png"
            })),
        ),
    ]);
    let session = Session {
        key: "s".into(),
        client: "Codex".into(),
        folder: "repo".into(),
    };
    let cancel = CancellationToken::new();

    // 1. Seed baseline for (7, 8, default scope).
    let seeded = get_window_state(
        decode(&args(
            json!({ "display_id": 7, "window_id": 8, "image": false }),
        ))
        .unwrap(),
        &session,
        &control,
        &cancel,
    )
    .await
    .unwrap();
    let Output::Content(seed_content) = seeded else {
        panic!("expected content");
    };
    assert_eq!(seed_content.len(), 1);
    assert_eq!(
        control.last_tree(7, 8, Scope::default()),
        Some(TreeSnapshot::complete(initial))
    );

    // 2. result: "none" must NOT call windowState and must NOT mutate TreeBaselines.
    let none_out = act_on_element(
        decode(&args(json!({
            "display_id": 7, "window_id": 8, "element": 1, "action": "press", "result": "none"
        })))
        .unwrap(),
        None,
        &control,
        &cancel,
    )
    .await
    .unwrap();
    let Output::Content(none_content) = none_out else {
        panic!("expected content");
    };
    assert_eq!(none_content.len(), 2);
    assert_eq!(none_content[0]["text"], "pressed it");
    let done_line = none_content[1]["text"].as_str().unwrap();
    assert!(
        done_line.starts_with("Done.") && done_line.contains("41"),
        "{done_line}"
    );
    assert_eq!(
        control.last_tree(7, 8, Scope::default()),
        Some(TreeSnapshot::complete(initial)),
        "result: \"none\" must leave TreeBaselines untouched"
    );

    // 3. Subsequent result: "changes" diffs against the untouched baseline with image: false.
    let diff_out = act_on_element(
        decode(&args(json!({
            "display_id": 7, "window_id": 8, "element": 1, "action": "press", "result": "changes"
        })))
        .unwrap(),
        None,
        &control,
        &cancel,
    )
    .await
    .unwrap();
    let Output::Content(diff_content) = diff_out else {
        panic!("expected content");
    };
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
async fn act_on_element_changes_skips_screenshots_while_state_keeps_them() {
    // 1. result: "changes" with no prior baseline returns full tree text with image: false.
    let (control, calls) = recording_script(vec![
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        (
            "windowState",
            Ok(json!({
                "tree": "[1] button \"OK\"",
                "elements": 1,
                "truncated": false,
                "data": "AAAA",
                "mimeType": "image/png"
            })),
        ),
    ]);
    let out = act_on_element(
        decode(&args(json!({
            "display_id": 7, "window_id": 8, "element": 1, "action": "press", "result": "changes"
        })))
        .unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let Output::Content(content) = out else {
        panic!("expected content");
    };
    assert_eq!(content.len(), 1);
    assert!(first_text(&content).contains("[1] button \"OK\""));
    assert!(!first_text(&content).contains("image shows"));
    assert_eq!(calls.lock()[2].1["image"], json!(false));

    // 2. result: "changes" when the action closes the window lists remaining windows without screenshot.
    let (control, called) = scripted(vec![
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        ("windowState", Err("not_found|window 8 is gone")),
        ("listWindows", Ok(json!({ "windows": [] }))),
    ]);
    let closed = act_on_element(
        decode(&args(json!({
            "display_id": 7, "window_id": 8, "element": 1, "action": "press", "result": "changes"
        })))
        .unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let Output::Content(closed_content) = closed else {
        panic!("expected content");
    };
    assert_eq!(closed_content.len(), 1);
    assert!(first_text(&closed_content).contains("closed window 8"));
    assert_eq!(
        *called.lock(),
        ["elementAction", "settle", "windowState", "listWindows"]
    );

    // 3. result: "state" still captures and returns the window image.
    let (control, calls) = recording_script(vec![
        ("elementAction", Ok(json!({}))),
        ("settle", Ok(json!({}))),
        (
            "windowState",
            Ok(json!({
                "tree": "[1] button \"OK\"",
                "elements": 1,
                "truncated": false,
                "data": shot()["data"],
                "mimeType": shot()["mimeType"]
            })),
        ),
    ]);
    let state_out = act_on_element(
        decode(&args(json!({
            "display_id": 7, "window_id": 8, "element": 1, "action": "press", "result": "state"
        })))
        .unwrap(),
        None,
        &control,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    let Output::Content(state_content) = state_out else {
        panic!("expected content");
    };
    assert_eq!(state_content.len(), 2);
    assert_eq!(state_content[1]["type"], "image");
    assert!(calls.lock()[2].1.get("image").is_none());
}
