//! The Viewer's header at its narrowest, on a 640 × 1600 display: the
//! primary button (Take Over, then Take Over for a Help Request, then
//! Let the agent Continue during a Takeover) beside Give | Take Back and Close,
//! and the buttons for what the agent waits for, with one display and with the
//! sidebar folded away.
//! Captures each under target/e2e with the language in its name, and checks
//! that the header's buttons end inside the Viewer. The Viewer shows on your
//! screen for a few seconds.
//!
//!     AGENTSCREEN_INSTANCE=e2e AGENTSCREEN_LANG=zh cargo e2e viewerheader
//!
//! Makes 2 displays.

use std::cell::Cell;
use std::process::ExitCode;

use agent_screen_tests::{
    Control, McpClient, capture, card_rect, check, e2e_eprintln, e2e_println, instance, json,
    now_ms, rect, run, sleep_ms, start_test_app, within,
};
use anyhow::{Context, Result};

/// The session of the display that brings the sidebar.
const OTHER: &str = "viewerheader-other";

fn main() -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("set AGENTSCREEN_INSTANCE");
        return ExitCode::FAILURE;
    }
    run(|| {
        start_test_app(&[])?;
        let control = Control::connect()?;
        let session = format!("viewerheader-{}", now_ms());
        let client = McpClient::start(&[("CLAUDE_CODE_SESSION_ID", &session)])?;
        let id = client
            .call(
                "create_display",
                json!({ "title": "Book a flight", "width": 640, "height": 1600 }),
            )?
            .display_id()
            .context("create_display gave no display_id")?;
        let other = Cell::new(0);
        let result = test(&control, &client, id, &other);
        control
            .call("debugTakeover", json!({ "displayId": id, "active": false }))
            .ok();
        control
            .call(
                "endDisplay",
                json!({ "sessionKey": OTHER, "displayId": other.get() }),
            )
            .ok();
        client.call("end_display", json!({ "display_id": id })).ok();
        control
            .call("debugShow", json!({ "surface": "collapse" }))
            .ok();
        client.close();
        result
    })
}

fn test(control: &Control, client: &McpClient, id: u64, other: &Cell<u64>) -> Result<()> {
    let lang = std::env::var("AGENTSCREEN_LANG").unwrap_or_else(|_| "system".into());
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    let shoot = |kind: &str| -> Result<()> {
        sleep_ms(500);
        let viewer = control.call("debugViewer", json!({}))?;
        let frame = rect(&viewer["frame"]).context("no Viewer frame")?;
        // The card, the window less the margin its shadow takes.
        let card = card_rect([frame[0], frame[1], frame[2], frame[3]]);
        let file = capture(
            &format!("viewerheader-{lang}-{kind}"),
            [card[0], card[1], card[2], 60.0],
        )?;
        e2e_println!("     {kind}: {} ({} pt wide)", file.display(), card[2]);
        // Close is the last button before the header's 28-pt icon buttons,
        // Collapse and, with a sidebar to fold, its toggle. Each comes after
        // an 8-pt gap, and 12 pt of padding end the header.
        let icons = if viewer["sidebar"]["switches"] == true {
            2.0
        } else {
            1.0
        };
        let close = rect(&viewer["close"]).context("no Close in the header")?;
        let card_right = card[0] - frame[0] + card[2];
        check(
            &format!("{kind}: the header's buttons fit the Viewer"),
            close[0] + close[2] <= card_right - 12.0 - 36.0 * icons + 0.5,
            format!("button {close:?}, Viewer {frame:?}"),
        );
        Ok(())
    };
    let waits = |sidebar: &str| -> Result<()> {
        for (wait, answer) in [
            ("hands-wait", "hands-wait-continue"),
            ("window-wait", "window-wait-keep"),
        ] {
            control.call("debugShow", json!({ "surface": wait, "displayId": id }))?;
            shoot(&format!("{wait}-{sidebar}"))?;
            control.call("debugShow", json!({ "surface": answer, "displayId": id }))?;
        }
        Ok(())
    };
    shoot("agent")?;
    waits("alone")?;
    let made = control.call(
        "createDisplay",
        json!({ "sessionKey": OTHER, "title": "Check the invoice", "width": 640, "height": 1600 }),
    )?;
    other.set(made["displayId"].as_u64().context("display id")?);
    let sidebar = || control.call("debugViewer", json!({})).unwrap_or_default()["sidebar"].clone();
    within(8, || sidebar()["switches"] == true);
    sleep_ms(1200);
    // The e2e instance keeps the fold an interrupted run left.
    let left_folded = sidebar()["folded"] == true;
    let fold = || control.call("debugViewerPick", json!({ "control": "sidebar" }));
    if !left_folded {
        fold()?;
        within(5, || sidebar()["folded"] == true);
        sleep_ms(800);
    }
    // Folding grew the card: drag it back to its narrowest.
    control.call("debugViewerResize", json!({ "dx": -100, "dy": -400 }))?;
    sleep_ms(800);
    shoot("folded")?;
    waits("folded")?;
    fold()?;
    control.call(
        "endDisplay",
        json!({ "sessionKey": OTHER, "displayId": other.get() }),
    )?;
    within(10, || sidebar()["switches"] == false);
    sleep_ms(800);
    client.call(
        "request_help",
        json!({ "display_id": id, "reason": "Sign in", "timeout_seconds": 1 }),
    )?;
    shoot("help")?;
    control.call("debugTakeover", json!({ "displayId": id, "active": true }))?;
    shoot("takeover")?;
    Ok(())
}
