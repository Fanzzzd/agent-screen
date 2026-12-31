//! An agent's display stays up while an update replaces the app: the next
//! version opens for real, as the same instance, and goes on with it.

use super::processes::{starting_with, starting_with_argument};
use super::{BUNDLE_ID, Bench, Debug, OWNER, PORT, version_of};
use agent_screen_model::update::Channel;
use agent_screen_tests::{
    Control, McpClient, allow_on_your_screen, bounds_of, bundle_debug, check, debug_app,
    e2e_println, field_app, json, out, pid_of, sh, sh_lenient, sleep_ms, socket_of,
    window_on_display, within,
};
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;
use std::time::Instant;

pub(super) fn displays(bench: &Bench) -> Result<()> {
    bundle_debug()?;
    let field = fs_err::canonicalize(field_app()?)?.join("Contents/MacOS/Field");
    let field = starting_with_argument(&format!("{} --selfupdate-field", field.display()));
    let result = update_under_an_agent(bench, &field);
    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", &field]);
    // macOS opened 0.0.2: no child of this script, so a failure leaves it.
    let app = bench.dir.join("displays/Agent Screen.app");
    let app = starting_with(&format!("{}/", app.display()));
    sh_lenient("/usr/bin/pkill", &["-f", &app]);
    result
}

/// The debug build as the version to install. Sparkle has macOS open it,
/// which passes on no environment: the bundle carries its own.
fn next_version(bench: &Bench) -> Result<PathBuf> {
    let app = bench.old("next", &debug_app())?;
    let env = json!({
        "AGENTSCREEN_INSTANCE": "e2e",
        "AGENTSCREEN_LANG": "en",
        "AGENTSCREEN_IDLE_SECS": "1000000",
        "AGENTSCREEN_TEST_UC_PEER": "none",
        "AGENTSCREEN_UPDATE_FEED": format!("http://127.0.0.1:{PORT}/appcast.xml"),
        "AGENTSCREEN_UPDATE_IDLE_SECS": "100000",
    });
    let plist = app.join("Contents/Info.plist");
    sh(
        "/usr/bin/plutil",
        &[
            "-insert",
            "LSEnvironment",
            "-json",
            &env.to_string(),
            &plist.to_string_lossy(),
        ],
    )?;
    Ok(app)
}

/// `fields` is the `pkill` pattern of the Field the agent launches.
fn update_under_an_agent(bench: &Bench, fields: &str) -> Result<()> {
    let _server = bench.serve()?;
    let next = next_version(bench)?;
    let app = Debug::launch_to(
        bench,
        "displays",
        Channel::Stable,
        &["0.0.2"],
        "100000",
        next,
    )?
    .downloaded("0.0.2");
    // The card shows by itself once the update is ready. 0.0.2 has no grants
    // and opens Settings.
    allow_on_your_screen(OWNER, 60_000, "the Update card and Settings");
    let agent = McpClient::start_from(&app.app)?;
    let display = agent
        .call("create_display", json!({ "title": "Update" }))?
        .display_id()
        .context("create_display gave no display_id")?;
    let launched = agent.call(
        "launch_app",
        json!({
            "display_id": display, "app": out().join("Field.app"),
            "arguments": ["--selfupdate-field"]
        }),
    )?;
    let window = launched
        .window()
        .context("launch_app gave no window")?
        .window_id;
    let field = pid_of(fields).context("Field's pid")?;
    let there = || window_on_display(field, window, display);
    check(
        "Field opens on the agent's display",
        there(),
        launched.text(),
    );

    app.press_restart("update-menu-restart")?;
    let pressed = Instant::now();
    let mut seen = Vec::new();
    let mut opened = false;
    while !opened && pressed.elapsed().as_secs() < 90 {
        if !there() {
            seen.push(pressed.elapsed());
        }
        if version_of(&app.app) == "0.0.2" {
            opened = Control::connect_to(&socket_of(Some("e2e"))).is_ok();
        }
        sleep_ms(50);
    }
    ensure!(opened, "0.0.2 didn't open\n{}", Bench::log(&app.app));
    e2e_println!("     back after {:?}", pressed.elapsed());
    check(
        "the display and its window stay up while 0.0.2 replaces 0.0.1",
        seen.is_empty(),
        format!("not there at {seen:?}"),
    );
    // The agent thinks for longer than the Disconnect Grace.
    sleep_ms(6000);
    let listed = agent.call("list_windows", json!({ "display_id": display }))?;
    let origin = listed.get("windows").as_array().and_then(|list| {
        list.iter()
            .find(|w| w["windowId"].as_u64() == Some(window))
            .map(|w| w["origin"].clone())
    });
    check(
        "the agent's next call finds its display and the window it launched",
        origin == Some(json!("launched")),
        listed.text(),
    );
    // Field first: its window would go to the user's screen.
    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", fields]);
    sleep_ms(500);
    agent.call("end_display", json!({ "display_id": display }))?;
    // The app closes a connection that says nothing for 10 s.
    Control::connect_to(&socket_of(Some("e2e")))?.call("debugQuit", json!({}))?;
    check(
        "quitting ends the display",
        within(5, || bounds_of(display).is_ok_and(|b| b[2] == 0.0)),
        format!("display {display} is still there"),
    );
    let holder = format!(
        "{}/Contents/MacOS/AgentScreen hold-displays",
        app.app.display()
    );
    let holder = starting_with_argument(&holder);
    let left = || sh_lenient("/usr/bin/pgrep", &["-f", &holder]);
    check(
        "no Display Holder outlives the app",
        within(5, || left().is_empty()),
        format!("{BUNDLE_ID}: {}", left()),
    );
    Ok(())
}
