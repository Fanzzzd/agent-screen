//! A downloaded update tells the user and installs by itself only when no
//! agent uses a display (ADR 0012, #380). `debugUpdateReady` hands the app
//! a made-up update as Sparkle does, whose install only counts, so nothing
//! restarts and nothing reaches /Applications.
//!
//! With an agent's display up, the Update card shows once per version and
//! the icon's tooltip names it; the same version again shows no card, and
//! the install waits. Restart to Update, on the card or in the menu,
//! installs without a warning, as the display outlives the restart. Once
//! the agent ends its display,
//! leaving Calculator on it for review, the Review Display still holds the
//! install; once Calculator quits and the display closes, the update
//! installs by itself.
//! After a restart of the app the version is still told, and with no
//! display the update installs by itself.
//!
//! First, with a feed on 127.0.0.1 and no display, a waiting 0.0.2 makes
//! way for the feed's 0.0.3, and installs when the feed can't be read.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e updatecard
//!
//! The card drops on a stage display, out of your sight; the stage stands
//! in for your screen and holds no install. Makes 3 displays: a stage
//! before and after the restart, and the agent's. Skips while
//! Calculator runs, since it may be yours; quits it after.

use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_screen_store::records::UpdateTold;
use agent_screen_tests::{
    Control, McpClient, check, e2e_only_main, json, open_stage, out, put_back_record, quit_app,
    run, running, skip, sleep_ms, start_test_app, stop_test_app, swap_record,
};
use anyhow::{Context, Result};
use serde_json::Value;

const ENV: &[(&str, &str)] = &[
    ("AGENTSCREEN_LANG", "en"),
    // The install watch checks every second, not every 30 s.
    ("AGENTSCREEN_UPDATE_IDLE_SECS", "1"),
];
const FEED_PORT: &str = "8769";
const FEED: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
  <channel>
    <item>
      <sparkle:version>0.0.3</sparkle:version>
      <sparkle:minimumSystemVersion>15.0</sparkle:minimumSystemVersion>
      <enclosure url="http://127.0.0.1/none.dmg" length="1" type="application/octet-stream"/>
    </item>
  </channel>
</rss>
"#;

fn main() -> ExitCode {
    e2e_only_main(|| {
        if running("Calculator") {
            skip("Calculator is running and may be yours");
        }
        run(|| {
            // Told already, so its card stays off your screen.
            let told = swap_record(Some(&UpdateTold("0.0.2".into())))?;
            let result = feed();
            stop_test_app();
            put_back_record(told);
            result?;
            start_test_app(ENV)?;
            let result = test();
            quit_app("Calculator");
            stop_test_app();
            result
        })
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

/// An update that waits, with the feed up and then down.
fn feed() -> Result<()> {
    let url = format!("http://127.0.0.1:{FEED_PORT}/appcast.xml");
    let env = [ENV, &[("AGENTSCREEN_UPDATE_FEED", url.as_str())]].concat();
    let dir = out().join("updatecard");
    fs_err::create_dir_all(&dir)?;
    fs_err::write(dir.join("appcast.xml"), FEED)?;
    let mut server = Command::new("/usr/bin/python3")
        .args(["-m", "http.server", FEED_PORT, "--bind", "127.0.0.1", "-d"])
        .arg(&dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let replaced = (|| {
        start_test_app(&env)?;
        let control = Control::connect()?;
        control.call("debugUpdateReady", json!({ "version": "0.0.2" }))?;
        wait(&control, 10_000, |s| s["pending"].is_null())
    })();
    server.kill().ok();
    server.wait().ok();
    let s = replaced?;
    check(
        "a newer version in the feed drops the update that waits and is the one to get",
        s["pending"].is_null() && s["target"] == "0.0.3" && installs(&s) == 0,
        s.to_string(),
    );

    stop_test_app();
    start_test_app(&env)?;
    let control = Control::connect()?;
    control.call("debugUpdateReady", json!({ "version": "0.0.2" }))?;
    let s = wait(&control, 10_000, |s| installs(s) > 0)?;
    check(
        "without a feed to read, the update that waits installs",
        s["pending"].is_null() && s["target"].is_null() && installs(&s) == 1,
        s.to_string(),
    );
    Ok(())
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

    control.call("debugShow", json!({ "surface": "update-card-later" }))?;
    let s = wait(&control, 2000, |s| s["card"]["shown"] == false)?;
    check(
        "Later puts the card away and the update still waits",
        s["card"]["shown"] == false && s["pending"] == version.as_str(),
        s.to_string(),
    );
    control.call("debugUpdateReady", json!({ "version": version }))?;
    // Three checks of the install watch, a second apart.
    sleep_ms(3500);
    let s = state(&control)?;
    check(
        "the same version again shows no card, and the agent's display holds the install",
        s["card"]["shown"] == false && installs(&s) == before,
        s.to_string(),
    );

    control.call("debugShow", json!({ "surface": "update-menu-restart" }))?;
    let s = wait(&control, 2000, |s| installs(s) > before)?;
    check(
        "Restart to Update in the menu restarts at once: the agent's display outlives it",
        installs(&s) == before + 1 && s["card"]["warned"] == false && s["card"]["shown"] == false,
        s.to_string(),
    );
    let next = format!("9.{secs}.1");
    control.call("debugUpdateReady", json!({ "version": next }))?;
    wait(&control, 3000, |s| s["card"]["shown"] == true)?;
    control.call("debugShow", json!({ "surface": "update-card-restart" }))?;
    let s = wait(&control, 2000, |s| installs(s) > before + 1)?;
    check(
        "and so does Restart to Update on the card",
        installs(&s) == before + 2 && s["card"]["warned"] == false && s["card"]["shown"] == false,
        s.to_string(),
    );
    let before = installs(&s);
    let version = next;
    control.call("debugUpdateReady", json!({ "version": version }))?;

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
        "a Review Display holds the install: its windows are mid-work",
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
