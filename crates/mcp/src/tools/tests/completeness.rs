use super::super::elements::{WindowState, wait_output};
use agent_screen_model::tree::{TreeSnapshot, TruncationReasons};
use serde_json::{Value, json};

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
