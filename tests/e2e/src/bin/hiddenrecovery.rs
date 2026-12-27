//! A cold launch's late-window watcher recovers a hidden app at its placement
//! deadline instead of ending while the app stays hidden. It first places a
//! hidden main window onto the Agent Display. Then an app that stops answering
//! Accessibility keeps its window hidden and exposed by `list_windows` with a
//! `place_window` instruction; once it answers, `place_window` clears that
//! state and a normal next launch works.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e hiddenrecovery
//!
//! Needs `LateWindow`, which this script builds. Makes 1 display. About 80 s.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    McpClient, ToolResult, check, e2e_println, json, kill_ours, late_window_app, our_binary,
    run_e2e, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    run_e2e(|| {
        let app = late_window_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        kill_ours(our_binary("LateWindow"));
        let result = test(app.to_str().context("app path")?);
        kill_ours(our_binary("LateWindow"));
        stop_test_app();
        result
    })
}

fn main_window(listed: &ToolResult, on_screen: bool) -> Option<u64> {
    let windows = listed.get("windows").as_array()?;
    windows
        .iter()
        .find(|w| w["title"] == "Main" && (w.get("offScreen").is_none() == on_screen))
        .and_then(|w| w["windowId"].as_u64())
}

fn pending_window(listed: &ToolResult) -> Option<(u64, String)> {
    let pending = listed.get("pendingRecovery").as_array()?.first()?;
    Some((
        pending["windowId"].as_u64()?,
        pending["instruction"].as_str()?.to_owned(),
    ))
}

fn has_pending(listed: &ToolResult) -> bool {
    listed.get("pendingRecovery").is_array()
}

fn test(app: &str) -> Result<()> {
    let client = McpClient::start(&[])?;
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;

    hidden_window_recovery(&client, id, app)?;
    kill_ours(our_binary("LateWindow"));
    sleep_ms(800);
    unresponsive_window_recovery(&client, id, app)?;
    kill_ours(our_binary("LateWindow"));
    sleep_ms(800);
    normal_launch_after_recovery(&client, id, app)?;

    client.call("end_display", json!({ "display_id": id }))?;
    client.close();
    Ok(())
}

fn hidden_window_recovery(client: &McpClient, id: u64, app: &str) -> Result<()> {
    // The app's main window shows on the user's screen before it hides, as a
    // cold app's window can, then the watchdog has to bring it back on its
    // own. That flash is the app's, before Agent Screen learns of it.
    agent_screen_tests::allow_on_your_screen(
        "LateWindow",
        600,
        "a hidden cold app's main window appears before it hides; the deadline recovery then places it on the Agent Display",
    );
    let launched = client.call(
        "launch_app",
        json!({ "display_id": id, "app": app, "environment": {
            "LATE_MAIN_MS": "4000", "LATE_HIDE_MAIN": "1",
        } }),
    )?;
    let first = launched.window().context("the loading window")?;
    check(
        "launch_app answers with the loading window",
        first.title == "Loading",
        launched.text(),
    );
    sleep_ms(6000);
    let before = client.call("list_windows", json!({ "display_id": id }))?;
    check(
        "the hidden main window has not reached the display before the deadline",
        main_window(&before, true).is_none(),
        before.text(),
    );

    let started = Instant::now();
    let mut placed = None;
    while started.elapsed() < Duration::from_secs(40) {
        sleep_ms(500);
        let listed = client.call("list_windows", json!({ "display_id": id }))?;
        placed = main_window(&listed, true);
        if placed.is_some() {
            break;
        }
    }
    check(
        "the cold-start timeout places the hidden main window on the display",
        placed.is_some(),
        "checked up to 40 s after launch_app answered",
    );
    let listed = client.call("list_windows", json!({ "display_id": id }))?;
    check(
        "a successful deadline recovery leaves no pending recovery",
        !has_pending(&listed),
        listed.text(),
    );
    e2e_println!("hidden placement recovery worked");
    Ok(())
}

fn unresponsive_window_recovery(client: &McpClient, id: u64, app: &str) -> Result<()> {
    // This app hides itself before making its main window, then its main
    // thread stops answering for longer than the cold-start timeout. The
    // watcher keeps it hidden and exposes the pending window to the agent.
    let busy = 42_000;
    let launched = client.call(
        "launch_app",
        json!({ "display_id": id, "app": app, "environment": {
            "LATE_MAIN_MS": "3000", "LATE_BUSY_MS": busy.to_string(),
            "LATE_FLUSH": "1", "LATE_HIDE_MAIN": "1",
        } }),
    )?;
    let first = launched.window().context("the second loading window")?;
    check(
        "launch_app answers with the second loading window",
        first.title == "Loading",
        launched.text(),
    );
    let launched_at = Instant::now();
    while launched_at.elapsed() < Duration::from_secs(48) {
        sleep_ms(500);
    }
    let mut pending = None;
    for _ in 0..10 {
        let listed = client.call("list_windows", json!({ "display_id": id }))?;
        pending = pending_window(&listed);
        if let Some((window, instruction)) = &pending {
            check(
                "the pending recovery names a window id and a place_window instruction",
                *window != 0 && instruction.contains("place_window"),
                instruction,
            );
            check(
                "the unresponsive hidden app's main window stays off screen",
                main_window(&listed, true).is_none(),
                listed.text(),
            );
            break;
        }
        sleep_ms(500);
    }
    let (window, _) = pending.context("pendingRecovery after the unresponsive timeout")?;
    e2e_println!("unresponsive app exposed pending window {window}");

    let placed = client.call(
        "place_window",
        json!({ "display_id": id, "window_id": window }),
    )?;
    check(
        "place_window recovers the still-hidden window once its app answers",
        placed.get("placed").as_bool() == Some(true),
        placed.text(),
    );
    sleep_ms(300);
    let listed = client.call("list_windows", json!({ "display_id": id }))?;
    check(
        "place_window clears the pending recovery and shows the window",
        !has_pending(&listed) && main_window(&listed, true) == Some(window),
        listed.text(),
    );
    Ok(())
}

fn normal_launch_after_recovery(client: &McpClient, id: u64, app: &str) -> Result<()> {
    let launched = client.call(
        "launch_app",
        json!({ "display_id": id, "app": app, "environment": { "LATE_MAIN_MS": "500" } }),
    )?;
    let first = launched
        .window()
        .context("the next launch's loading window")?;
    check(
        "a normal next launch starts after recovery",
        first.title == "Loading",
        launched.text(),
    );
    let mut next = None;
    for _ in 0..30 {
        sleep_ms(300);
        let listed = client.call("list_windows", json!({ "display_id": id }))?;
        next = main_window(&listed, true);
        if next.is_some() {
            break;
        }
    }
    check(
        "a normal next launch reaches the display",
        next.is_some(),
        "",
    );
    Ok(())
}
