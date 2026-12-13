//! App Notes (ADR 0037) on the real path: one session records a note for
//! Calculator with `app_notes`, a credential is refused, and another
//! session gets the note with its `launch_app` and not again with its
//! `get_window_state`; its next session after a change sees it once more.
//! The e2e instance keeps its own notes, so the user's never change.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e appnotes
//!
//! Makes 1 display. Skips while Calculator runs, since it may be yours;
//! quits Calculator after and resets Calculator's note.

use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, check, instance, json, quit_app, run, running, skip, sleep_ms, start_test_app,
    stop_test_app,
};
use anyhow::{Context, Result};

const CALCULATOR: &str = "com.apple.calculator";
const NOTE: &str = "- Press digits with act_on_element press; the display is a static text.";

fn main() -> ExitCode {
    if instance().is_none() {
        agent_screen_tests::e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    if running("Calculator") {
        skip("Calculator is running and may be yours");
    }
    run(|| {
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test();
        quit_app("Calculator");
        if let Ok(client) = McpClient::start(&[]) {
            client
                .call(
                    "app_notes",
                    json!({ "action": "reset", "bundle_id": CALCULATOR }),
                )
                .ok();
            client.close();
        }
        stop_test_app();
        result
    })
}

fn test() -> Result<()> {
    // One session records the note.
    let writer = McpClient::start(&[])?;
    let secret = writer.tool(
        "app_notes",
        json!({ "action": "set", "bundle_id": CALCULATOR, "note": "password=hunter22!" }),
    )?;
    check(
        "a note that looks like a credential is refused",
        secret.is_error && secret.first_text().contains("never credentials"),
        secret.first_text(),
    );
    let set = writer.call(
        "app_notes",
        json!({ "action": "set", "bundle_id": CALCULATOR, "note": NOTE }),
    )?;
    check(
        "set records a learned note",
        set.get("note") == NOTE && set.get("source") == "learned",
        set.first_text(),
    );
    let again = writer.call(
        "app_notes",
        json!({ "action": "append", "bundle_id": CALCULATOR, "note": NOTE }),
    )?;
    check(
        "append leaves out a line the note has",
        *again.get("changed") == false && again.get("note") == NOTE,
        again.first_text(),
    );
    let listed = writer.call("app_notes", json!({ "action": "list" }))?;
    let notes = listed.get("notes").as_array().cloned().unwrap_or_default();
    check(
        "list shows the learned note and the built-in ones",
        notes.iter().any(|n| n["bundleId"] == CALCULATOR)
            && notes
                .iter()
                .any(|n| n["bundleId"] == "com.tencent.WeWorkMac" && n["source"] == "builtIn"),
        listed.first_text(),
    );
    writer.close();

    // Another session gets it with its first look at the app.
    let reader = McpClient::start(&[])?;
    let made = reader.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;
    let launched = reader.call(
        "launch_app",
        json!({ "display_id": id, "app": "Calculator" }),
    )?;
    check(
        "launch_app names the app and brings its note",
        launched.get("bundleId") == CALCULATOR && launched.get("appNote")["note"] == NOTE,
        launched.first_text(),
    );
    sleep_ms(800);
    let window = launched
        .window()
        .map(|w| w.window_id)
        .context("no Calculator window")?;
    let state = reader.tool(
        "get_window_state",
        json!({ "display_id": id, "window_id": window, "image": false, "max_depth": 0 }),
    )?;
    check(
        "get_window_state names the bundle id and doesn't repeat the note",
        state.first_text().contains(CALCULATOR) && !state.text().contains("App note for"),
        state.first_text().lines().next().unwrap_or_default(),
    );

    // A change another session makes shows once more, in get_window_state.
    let editor = McpClient::start(&[])?;
    let appended = editor.call(
        "app_notes",
        json!({ "action": "append", "bundle_id": CALCULATOR, "note": "- Escape clears." }),
    )?;
    check(
        "append adds a new line",
        *appended.get("changed") == true,
        appended.first_text(),
    );
    editor.close();
    let changed = reader.tool(
        "get_window_state",
        json!({ "display_id": id, "window_id": window, "image": false, "max_depth": 0 }),
    )?;
    check(
        "the changed note leads the next get_window_state",
        changed
            .first_text()
            .starts_with(&format!("App note for {CALCULATOR} (learned"))
            && changed.first_text().ends_with("- Escape clears."),
        changed.first_text(),
    );
    let quiet = reader.tool(
        "get_window_state",
        json!({ "display_id": id, "window_id": window, "image": false, "max_depth": 0 }),
    )?;
    check(
        "and only once",
        !quiet.text().contains("App note for"),
        quiet.first_text().lines().next().unwrap_or_default(),
    );

    // Delete leaves nothing to show.
    let deleted = reader.call(
        "app_notes",
        json!({ "action": "delete", "bundle_id": CALCULATOR }),
    )?;
    let got = reader.call(
        "app_notes",
        json!({ "action": "get", "bundle_id": CALCULATOR }),
    )?;
    check(
        "delete removes the note",
        *deleted.get("removed") == true && got.get("note").is_null(),
        got.first_text(),
    );
    reader.call("end_display", json!({ "display_id": id }))?;
    reader.close();
    Ok(())
}
