//! A downloaded update tells the user and installs by itself only when no
//! agent uses a display (ADR 0012, #380). `debugUpdateReady` hands the app
//! a made-up update as Sparkle does, whose install only counts, so nothing
//! restarts and nothing reaches /Applications.
//!
//! With an agent's display up, the Update card shows once per version and
//! the icon's tooltip names it; Restart to Update, on the card or in the
//! menu, warns in one line and installs nothing; the same version again
//! shows no card, and the install waits. Once the agent ends its display,
//! leaving Calculator on it for review, the Review Display still holds the
//! install; once Calculator quits and the display closes, the update
//! installs by itself.
//! After a restart of the app the version is still told, and with no
//! display the update installs by itself.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e updatecard
//!
//! The card drops on a stage display, out of your sight; the stage stands
//! in for your screen and holds no install. Makes 3 displays: a stage
//! before and after the restart, and the agent's. Skips while
//! Calculator runs, since it may be yours; quits it after.

use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_screen_tests::{
    Control, McpClient, check, e2e_eprintln, instance, json, open_stage, quit_app, run, running,
    skip, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use serde_json::Value;

const ENV: &[(&str, &str)] = &[
    ("AGENTSCREEN_LANG", "en"),
    // The install watch checks every second, not every 30 s.
    ("AGENTSCREEN_UPDATE_IDLE_SECS", "1"),
];

fn main() -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    if running("Calculator") {
        skip("Calculator is running and may be yours");
    }
    run(|| {
        start_test_app(ENV)?;
        let result = test();
        quit_app("Calculator");
        stop_test_app();
        result
    })
}

fn state(control: &Control) -> Result<Value> {
    control.call("debugUpdateState", json!({}))
}

/// The update state once `ok` holds, or after `ms`.
fn wait(control: &Control, ms: u64, ok: impl Fn(&Value) -> bool) -> Result<Value> {
    let mut last = state(control)?;
    for _ in 0..ms / 100 {
        if ok(&last) {
            break;
        }
        sleep_ms(100);
        last = state(control)?;
    }
    Ok(last)
}

fn installs(state: &Value) -> u64 {
    state["installs"].as_u64().unwrap_or(u64::MAX)
}

fn test() -> Result<()> {
    // A version no earlier run told, so the card shows its first time.
    let secs = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let version = format!("9.{secs}.0");
    let control = Control::connect()?;
    open_stage(&control)?;
    let client = McpClient::start(&[])?;
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;

    control.call("debugUpdateReady", json!({ "version": version }))?;
    let s = wait(&control, 3000, |s| s["card"]["shown"] == true)?;
    check(
        "a downloaded update shows the Update card with its version",
        s["card"]["shown"] == true && s["card"]["showing"] == version.as_str(),
        s.to_string(),
    );
    let before = installs(&s);
    let icon = control.call("debugIcon", json!({}))?;
    check(
        "the icon's tooltip names the update until it installs",
        icon["update"] == version.as_str(),
        icon.to_string(),
    );

    control.call("debugShow", json!({ "surface": "update-card-restart" }))?;
    let s = state(&control)?;
    check(
        "Restart to Update with an agent's display up warns and installs nothing",
        s["card"]["warned"] == true
            && s["card"]["shown"] == true
            && installs(&s) == before
            && s["pending"] == version.as_str(),
        s.to_string(),
    );
    control.call("debugShow", json!({ "surface": "update-card-later" }))?;
    let s = wait(&control, 2000, |s| s["card"]["shown"] == false)?;
    check(
        "Later puts the card away and the update still waits",
        s["card"]["shown"] == false && s["pending"] == version.as_str(),
        s.to_string(),
    );
    control.call("debugShow", json!({ "surface": "update-menu-restart" }))?;
    let s = wait(&control, 2000, |s| s["card"]["shown"] == true)?;
    check(
        "Restart to Update in the menu shows the card's warning instead of restarting",
        s["card"]["shown"] == true && s["card"]["warned"] == true && installs(&s) == before,
        s.to_string(),
    );
    control.call("debugShow", json!({ "surface": "update-card-later" }))?;

    control.call("debugUpdateReady", json!({ "version": version }))?;
    // Three checks of the install watch, a second apart.
    sleep_ms(3500);
    let s = state(&control)?;
    check(
        "the same version again shows no card, and the agent's display holds the install",
        s["card"]["shown"] == false && installs(&s) == before && s["agentDisplays"] == 1,
        s.to_string(),
    );

    client.call(
        "launch_app",
        json!({ "display_id": id, "app": "Calculator" }),
    )?;
    sleep_ms(1000);
    let ended = client.call("end_display", json!({ "display_id": id }))?;
    let review = ended.get("review").as_array().cloned().unwrap_or_default();
    check(
        "the agent's display ends with Calculator left for review",
        !review.is_empty(),
        ended.first_text(),
    );
    sleep_ms(3500);
    let s = state(&control)?;
    check(
        "a Review Display holds the install: its windows would close mid-work",
        installs(&s) == before && !s["pending"].is_null(),
        s.to_string(),
    );
    // The Review Display closes with its last window.
    quit_app("Calculator");
    let s = wait(&control, 8000, |s| installs(s) > before)?;
    check(
        "once the Review Display closes, the update installs by itself",
        installs(&s) == before + 1 && s["pending"].is_null() && s["card"]["shown"] == false,
        s.to_string(),
    );
    let icon = control.call("debugIcon", json!({}))?;
    check(
        "the icon's tooltip drops the update once it installed",
        icon["update"].is_null(),
        icon.to_string(),
    );
    client.close();

    stop_test_app();
    start_test_app(ENV)?;
    let control = Control::connect()?;
    open_stage(&control)?;
    control.call("debugUpdateReady", json!({ "version": version }))?;
    // Before the install watch's second check.
    sleep_ms(600);
    let s = state(&control)?;
    check(
        "after a restart the version is still told: no card",
        s["card"]["shown"] == false && s["card"]["told"] == version.as_str(),
        s.to_string(),
    );
    let s = wait(&control, 6000, |s| installs(s) >= 1)?;
    check(
        "with no display up, the update installs by itself",
        installs(&s) == 1 && s["pending"].is_null(),
        s.to_string(),
    );
    Ok(())
}
