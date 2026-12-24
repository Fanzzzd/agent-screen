//! An agent's display stays up while an update replaces the app: the next
//! version opens for real, as the same instance, and goes on with it.

use super::{BUNDLE_ID, Bench, Debug, OWNER, PORT, version_of};
use agent_screen_model::update::Channel;
use agent_screen_tests::{
    Control, McpClient, allow_on_your_screen, bounds_of, bundle_debug, check, debug_app,
    e2e_println, field_app, json, out, pid_of, sh, sh_lenient, sleep_ms, socket_of,
    window_on_display, within,
};
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::time::Instant;

pub(super) fn displays(bench: &Bench) -> Result<()> {
    bundle_debug()?;
    field_app()?;
    let result = update_under_an_agent(bench);
    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "selfupdate-field"]);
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

fn update_under_an_agent(bench: &Bench) -> Result<()> {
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
    let field = pid_of("selfupdate-field").context("Field's pid")?;
    let there = || window_on_display(field, window, display);
    check(
        "Field opens on the agent's display",
        there(),
        launched.text(),
    );

    allow_on_your_screen(OWNER, 60_000, "the Update card");
    app.press_restart("update-menu-restart")?;
    let pressed = Instant::now();
    let mut seen = Vec::new();
    let mut new = None;
    while new.is_none() && pressed.elapsed().as_secs() < 90 {
        if !there() {
            seen.push(pressed.elapsed());
        }
        if version_of(&app.app) == "0.0.2" {
            new = Control::connect_to(&socket_of(Some("e2e"))).ok();
        }
        sleep_ms(50);
    }
    let new = new.with_context(|| format!("0.0.2 didn't open\n{}", Bench::log(&app.app)))?;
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
    // macOS opened 0.0.2, so it has the grants the user gave Agent Screen
    // Dev itself, and none a terminal lent 0.0.1.
    let again = agent.call("create_display", json!({ "title": "Update" }))?;
    if again.text().contains("is missing the macOS") {
        e2e_println!("skip create_display after the update: 0.0.2 has no grants of its own");
    } else {
        check(
            "and create_display returns the same one",
            again.display_id() == Some(display) && again.get("reused") == &json!(true),
            again.text(),
        );
    }
    // Field first: its window would go to the user's screen.
    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "selfupdate-field"]);
    sleep_ms(500);
    agent.call("end_display", json!({ "display_id": display }))?;
    check(
        "ending it removes it",
        within(5, || bounds_of(display).is_ok_and(|b| b[2] == 0.0)),
        format!("display {display} is still there"),
    );
    new.send("debugQuit", json!({})).ok();
    sleep_ms(1500);
    let left = sh_lenient("/usr/bin/pgrep", &["-lf", "hold-displays"]);
    check(
        "no Display Holder outlives the app",
        !left.contains(&*bench.dir.to_string_lossy()),
        format!("{BUNDLE_ID}: {left}"),
    );
    Ok(())
}
