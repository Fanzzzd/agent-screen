//! Settings' update channel (ADR 0012): Nightly and Stable, as a click on
//! that segment of the Updates row, change the feed Sparkle's next check
//! reads, keep the choice in `update-channel-e2e.json` across a restart,
//! and never write the user's `update-channel-default.json`. The app's
//! diagnostics name the channel, for reports.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e updatechannel
//!
//! Makes no display. Opens Settings at the row for a moment.

use std::path::PathBuf;
use std::process::ExitCode;

use agent_screen_tests::{
    Control, check, instance, json, run, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use serde_json::Value;

const STABLE: &str = "https://github.com/Fanzzzd/agent-screen/releases/latest/download/appcast.xml";
const NIGHTLY: &str =
    "https://github.com/Fanzzzd/agent-screen/releases/download/nightly/appcast.xml";

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        let mine = file("e2e");
        let before = std::fs::read(&mine).ok();
        // Start from no setting: the default channel.
        let _ = std::fs::remove_file(&mine);
        let user = file("default");
        let user_before = std::fs::read(&user).ok();
        let result = test(&mine);
        stop_test_app();
        check(
            "the user's update-channel-default.json is as it was",
            std::fs::read(&user).ok() == user_before,
            user.display().to_string(),
        );
        // Put back what an earlier run of the e2e instance left.
        match before {
            Some(bytes) => std::fs::write(&mine, bytes)?,
            None => {
                let _ = std::fs::remove_file(&mine);
            }
        }
        result
    })
}

fn file(instance: &str) -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join("Library/Application Support/Agent Screen")
        .join(format!("update-channel-{instance}.json"))
}

fn saved(path: &PathBuf) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value["channel"].as_str().map(str::to_string)
}

fn state(control: &Control) -> Result<Value> {
    control.call("debugUpdateState", json!({}))
}

fn start() -> Result<Control> {
    // The real feeds: no test feed in place of the channel's.
    start_test_app(&[("AGENTSCREEN_LANG", "en"), ("AGENTSCREEN_UPDATE_FEED", "")])?;
    Control::connect()
}

fn test(mine: &PathBuf) -> Result<()> {
    let control = start()?;
    let first = state(&control)?;
    check(
        "with no setting the channel is Stable, on the latest release's feed",
        first["channel"] == "stable" && first["feed"] == STABLE,
        first.to_string(),
    );
    let version = first["version"].as_str().unwrap_or_default().to_string();
    check(
        "the app names its version",
        !version.is_empty(),
        first.to_string(),
    );

    control.call("debugShow", json!({ "surface": "setup-updates" }))?;
    sleep_ms(500);
    let picked = control.call("debugShow", json!({ "surface": "update-nightly" }))?;
    check(
        "Nightly in Settings switches the feed to the nightly pre-release's",
        picked["changed"] == true && picked["channel"] == "nightly" && picked["feed"] == NIGHTLY,
        picked.to_string(),
    );
    check(
        "the choice is kept in update-channel-e2e.json",
        saved(mine).as_deref() == Some("nightly"),
        format!("{:?}", std::fs::read_to_string(mine).ok()),
    );
    let again = control.call("debugShow", json!({ "surface": "update-nightly" }))?;
    check(
        "picking the same channel again changes nothing",
        again["changed"] == false,
        again.to_string(),
    );
    let diagnostics = control.call("getDiagnostics", json!({}))?;
    check(
        "the app's diagnostics name the channel",
        diagnostics["updateChannel"] == "nightly",
        diagnostics["updateChannel"].to_string(),
    );
    drop(control);

    stop_test_app();
    let control = start()?;
    let after = state(&control)?;
    check(
        "after a restart the app is still on Nightly",
        after["channel"] == "nightly" && after["feed"] == NIGHTLY,
        after.to_string(),
    );

    // A downloaded nightly waits while on Nightly, is dropped on leaving
    // Nightly, and an in-flight nightly finishing afterward is ignored.
    control.call(
        "debugUpdateReady",
        json!({ "version": "0.1.50-nightly.20261204.1" }),
    )?;
    let queued = state(&control)?;
    check(
        "a nightly update queues while on Nightly",
        queued["pending"] == "0.1.50-nightly.20261204.1",
        queued.to_string(),
    );

    let back = control.call("debugShow", json!({ "surface": "update-stable" }))?;
    check(
        "Stable goes back to the latest release's feed",
        back["changed"] == true && back["channel"] == "stable" && back["feed"] == STABLE,
        back.to_string(),
    );
    check(
        "and is kept",
        saved(mine).as_deref() == Some("stable"),
        format!("{:?}", std::fs::read_to_string(mine).ok()),
    );
    let dropped = state(&control)?;
    check(
        "switching to Stable drops any pending nightly",
        dropped["pending"].is_null(),
        dropped.to_string(),
    );
    control.call(
        "debugUpdateReady",
        json!({ "version": "0.1.50-nightly.20261204.2" }),
    )?;
    let last = state(&control).context("update state")?;
    check(
        "a nightly finishing on Stable is ignored",
        last["channel"] == "stable" && last["pending"].is_null(),
        last.to_string(),
    );
    Ok(())
}
