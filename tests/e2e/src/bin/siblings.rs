//! Two documents of one native app lie over each other on the display. A
//! click that names the covered one reaches it, and the other goes behind
//! with its sheet. The named window's own sheet, and a dialog that stands
//! alone, stay above it and take the click. While the app is stopped and
//! can't bring the window forward, the click is refused. The user's pointer
//! and front app stay.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e siblings
//!
//! Makes one display.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, check, cursor, find_window_titled, json, kill_ours, our_binary, probe, run_e2e,
    sh_lenient, siblings_app, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};

const KEY: &str = "siblings";

fn main() -> ExitCode {
    run_e2e(|| {
        let app = siblings_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&app.to_string_lossy());
        kill_ours(our_binary("Siblings"));
        stop_test_app();
        result
    })
}

fn signal(name: &str) {
    let _ = sh_lenient("/usr/bin/pkill", &[name, "-x", "Siblings"]);
}

/// What a window's title says it took, once it reads `wanted` or a second
/// has passed.
fn told(control: &Control, id: u64, wanted: &str) -> Result<String> {
    let name = wanted.split(' ').next().unwrap_or_default();
    let mut title = String::new();
    for _ in 0..10 {
        title = find_window_titled(control, id, name)?
            .and_then(|w| w["title"].as_str().map(str::to_owned))
            .unwrap_or_default();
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
        json!({ "sessionKey": KEY, "title": "Siblings", "width": 1000, "height": 600 }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    let (pointer, front) = (cursor(), probe(&["front"])?);
    control.call(
        "launchApp",
        json!({ "sessionKey": KEY, "displayId": id, "app": app }),
    )?;
    sleep_ms(1500);
    let mut windows = Vec::new();
    for name in ["first", "second"] {
        let window = find_window_titled(&control, id, name)?
            .with_context(|| format!("no {name} window on the display"))?["windowId"]
            .clone();
        control.call(
            "placeWindow",
            json!({
                "sessionKey": KEY, "displayId": id, "windowId": window,
                "x": 200, "y": 100, "width": 480, "height": 348,
            }),
        )?;
        windows.push(window);
    }
    // In both documents, the sheet and the dialog.
    let click = |window: usize| {
        control.call(
            "click",
            json!({
                "sessionKey": KEY, "displayId": id, "windowId": windows[window],
                "x": 440, "y": 270,
            }),
        )
    };
    let took = |what: &str, window: usize, wanted: [&str; 2]| -> Result<()> {
        let clicked = click(window);
        let seen = [
            told(&control, id, wanted[0])?,
            told(&control, id, wanted[1])?,
        ];
        check(
            what,
            clicked.is_ok() && seen == wanted,
            format!("{seen:?}, {clicked:?}"),
        );
        Ok(())
    };

    took(
        "a click that names the covered document reaches it",
        0,
        ["first clicks=1 sheet=0", "second clicks=0"],
    )?;
    took(
        "and back in the other",
        1,
        ["first clicks=1 sheet=0", "second clicks=1"],
    )?;

    signal("-STOP");
    let refused = click(0);
    signal("-CONT");
    let why = format!("{refused:?}");
    sleep_ms(500);
    check(
        "a click is refused while the app can't bring its window forward",
        refused.is_err() && why.contains("of the same app covers that point"),
        why,
    );
    took(
        "the refused click never arrived",
        1,
        ["first clicks=1 sheet=0", "second clicks=2"],
    )?;

    signal("-USR1");
    sleep_ms(1000);
    took(
        "the named document comes forward with its sheet, which takes the click",
        0,
        ["first clicks=1 sheet=1", "second clicks=2"],
    )?;
    took(
        "the sheet goes behind with its document",
        1,
        ["first clicks=1 sheet=1", "second clicks=3"],
    )?;
    signal("-USR1");
    sleep_ms(1000);

    signal("-USR2");
    sleep_ms(500);
    took(
        "a dialog that stands alone stays above the named document",
        0,
        ["dialog clicks=1", "first clicks=1 sheet=1"],
    )?;
    signal("-USR2");
    sleep_ms(500);
    took(
        "with the dialog gone, the named document takes the click",
        0,
        ["first clicks=2 sheet=1", "second clicks=3"],
    )?;

    let now = (cursor(), probe(&["front"])?);
    check(
        "the user's pointer and front app stay",
        (now.0.x, now.0.y, &now.1) == (pointer.x, pointer.y, &front),
        format!("{pointer:?} {front:?} then {now:?}"),
    );
    control
        .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
        .ok();
    Ok(())
}
