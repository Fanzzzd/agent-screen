//! An agent works in two windows of one native app in the background. An app
//! that isn't active drops clicks, and keys go to its key window, so each
//! switch between the windows must reach the right one the first time: every
//! click counts once and every text lands in the window clicked before it.
//! The user's pointer and front app stay.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e twowindows
//!
//! Makes one display.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, check, cursor, find_window_titled, json, kill_ours, our_binary, probe, run_e2e,
    sleep_ms, start_test_app, stop_test_app, two_windows_app,
};
use anyhow::{Context, Result};
use serde_json::Value;

const KEY: &str = "twowindows";
const ROUNDS: usize = 5;

fn main() -> ExitCode {
    run_e2e(|| {
        let app = two_windows_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&app.to_string_lossy());
        kill_ours(our_binary("TwoWindows"));
        stop_test_app();
        result
    })
}

fn window(control: &Control, id: u64, name: &str) -> Result<Value> {
    for _ in 0..50 {
        if let Some(window) = find_window_titled(control, id, &format!("{name} clicks="))? {
            return Ok(window);
        }
        sleep_ms(100);
    }
    anyhow::bail!("no {name} window on the display")
}

/// The window's title, once it is `wanted` or a second has passed.
fn title(control: &Control, id: u64, name: &str, wanted: &str) -> Result<String> {
    let mut title = String::new();
    for _ in 0..10 {
        title = window(control, id, name)?["title"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if title == wanted {
            break;
        }
        sleep_ms(100);
    }
    Ok(title)
}

fn test(app: &str) -> Result<()> {
    let control = Control::connect()?;
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Two windows", "width": 1000, "height": 600 }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    let (pointer, front) = (cursor(), probe(&["front"])?);
    control.call(
        "launchApp",
        json!({ "sessionKey": KEY, "displayId": id, "app": app }),
    )?;

    let names = ["left", "right"];
    // Side by side, so no click on one lands on the other. A window that comes
    // late is centered as it arrives.
    sleep_ms(1500);
    for (name, x) in names.iter().zip([20, 480]) {
        let window_id = &window(&control, id, name)?["windowId"];
        control.call(
            "placeWindow",
            json!({
                "sessionKey": KEY, "displayId": id, "windowId": window_id,
                "x": x, "y": 60, "width": 360, "height": 268,
            }),
        )?;
    }
    let mut texts = [String::new(), String::new()];
    for round in 1..=ROUNDS {
        for (name, text) in names.iter().zip(&mut texts) {
            let shown = window(&control, id, name)?;
            let side = |key: &str| shown[key].as_f64().with_context(|| format!("window {key}"));
            control.call(
                "click",
                json!({
                    "sessionKey": KEY, "displayId": id,
                    "x": side("x")? + side("width")? / 2.0,
                    "y": side("y")? + side("height")? / 2.0,
                }),
            )?;
            let typed = format!("{}{round}", &name[..1]);
            control.call(
                "type",
                json!({ "sessionKey": KEY, "displayId": id, "text": typed }),
            )?;
            text.push_str(&typed);
            let wanted = format!("{name} clicks={round} text={text}");
            let seen = title(&control, id, name, &wanted)?;
            check(
                &format!("round {round}: the {name} window took one click and its text"),
                seen == wanted,
                seen,
            );
        }
    }

    let now = (cursor(), probe(&["front"])?);
    check(
        "the user's pointer and front app stay",
        (now.0.x, now.0.y, &now.1) == (pointer.x, pointer.y, &front),
        format!(
            "{:?} then {:?}",
            (pointer.x, pointer.y, &front),
            (now.0.x, now.0.y, &now.1)
        ),
    );
    control.call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))?;
    Ok(())
}
