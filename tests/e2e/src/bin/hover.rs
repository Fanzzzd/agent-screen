//! An agent hovers in a native window without the user's pointer. A button
//! that shows only under the pointer stays while the agent's pointer rests
//! there and takes a click, and the hover ends when the agent moves away or
//! presses an element elsewhere. No
//! native tooltip opens: it would show beside the user's pointer. That
//! pointer and the user's front app stay.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e hover
//!
//! Makes one display.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, allow_on_your_screen, check, cursor, element_line, find_window_titled, focused_window,
    front_pid, hover_app, json, kill_ours, normal_windows, our_binary, pid_of, probe, run_e2e, sh,
    sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

const KEY: &str = "hover";

fn main() -> ExitCode {
    run_e2e(|| {
        let app = hover_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&app.to_string_lossy());
        kill_ours(our_binary("Hover"));
        stop_test_app();
        result
    })
}

fn window(control: &Control, id: u64) -> Result<Value> {
    for _ in 0..50 {
        if let Some(window) = find_window_titled(control, id, "hover shown=")? {
            return Ok(window);
        }
        sleep_ms(100);
    }
    anyhow::bail!("no hover window")
}

/// Wait up to `ms` for the window's title to hold `part`.
fn title_with(control: &Control, id: u64, part: &str, ms: u64) -> Result<(bool, String)> {
    let mut title = String::new();
    for _ in 0..=ms / 100 {
        title = window(control, id)?["title"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if title.contains(part) {
            return Ok((true, title));
        }
        sleep_ms(100);
    }
    Ok((false, title))
}

/// Whether `window` is above `other`, when both show.
fn order(window: u64, other: u64) -> Result<Option<bool>> {
    let order = probe(&["order"])?;
    let place = |id: u64| order.lines().position(|l| l.trim() == id.to_string());
    Ok(place(window).zip(place(other)).map(|(a, b)| a < b))
}

fn test(app: &str) -> Result<()> {
    let control = Control::connect()?;
    // The app starts before the agent has a display, as one of the user's.
    allow_on_your_screen("Hover", 15_000, "the user opened it before handing it over");
    sh("/usr/bin/open", &["-g", app])?;
    let pid = pid_of("Hover").context("Hover didn't start")?;
    let mut own = Vec::new();
    for _ in 0..50 {
        own = normal_windows(pid.cast_signed());
        if !own.is_empty() {
            break;
        }
        sleep_ms(100);
    }
    let (user_window, _) = own.first().context("Hover opened no window")?;
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Hover", "width": 1000, "height": 600 }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    control.call(
        "debugHandOver",
        json!({ "displayId": id, "windowId": user_window }),
    )?;
    let shown = window(&control, id)?;
    let side = |name: &str| {
        shown[name]
            .as_f64()
            .with_context(|| format!("window {name}"))
    };
    let (left, bottom) = (side("x")?, side("y")? + side("height")?);
    // From the content's lower left corner, as the app places its views.
    let at = |x: f64, y: f64| json!({ "sessionKey": KEY, "displayId": id, "x": left + x, "y": bottom - y });
    let (pointer, front) = (cursor(), probe(&["front"])?);

    let moved = control.call("move", at(80.0, 140.0))?;
    let (ok, title) = title_with(&control, id, "shown=1", 1000)?;
    check("a hover shows the button", ok, format!("{title} {moved}"));
    // The button hides 0.4 s after the pointer leaves.
    sleep_ms(2500);
    let (ok, title) = title_with(&control, id, "shown=1", 0)?;
    check("it stays while the pointer rests there", ok, title);
    control.call("click", at(80.0, 56.0))?;
    let (ok, title) = title_with(&control, id, "pressed=1", 1000)?;
    check("a click presses it", ok, title);

    // As operate and act_on_element press it, without a click.
    control.call("move", at(80.0, 140.0))?;
    ensure!(
        title_with(&control, id, "shown=1", 1000)?.0,
        "setup: no hover"
    );
    let on = |more: Value| {
        let mut asked =
            json!({ "sessionKey": KEY, "displayId": id, "windowId": shown["windowId"] });
        if let (Some(asked), Some(more)) = (asked.as_object_mut(), more.as_object()) {
            asked.extend(more.clone());
        }
        asked
    };
    let read = control.call("windowState", on(json!({})))?;
    let tree = read["tree"].as_str().unwrap_or_default();
    check(
        "an icon button without a name shows its tooltip's text",
        tree.contains("button help=\"Archive\""),
        tree,
    );
    let (line, _) = element_line(tree, "Export")?;
    let element: u64 = line
        .trim_start()
        .trim_start_matches('[')
        .split(']')
        .next()
        .unwrap_or_default()
        .parse()?;
    control.call(
        "elementAction",
        on(json!({ "element": element, "action": "press" })),
    )?;
    let (pressed, _) = title_with(&control, id, "pressed=2", 1000)?;
    let (hidden, title) = title_with(&control, id, "shown=0", 1500)?;
    check(
        "pressed by its number, the button takes the pointer along",
        pressed && hidden,
        title,
    );

    control.call("move", at(80.0, 140.0))?;
    ensure!(
        title_with(&control, id, "shown=1", 1000)?.0,
        "setup: no hover"
    );
    control.call("move", at(240.0, 140.0))?;
    let (ok, title) = title_with(&control, id, "shown=0", 1000)?;
    check("moving away hides the button", ok, title);
    sleep_ms(4000);
    let (ok, title) = title_with(&control, id, "tip=0", 0)?;
    check("no tooltip opens on the user's screen", ok, title);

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
    let users = front_pid().map_or(0, focused_window);
    let raised = order(*user_window, users)?;
    control.call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))?;
    let mut back = None;
    for _ in 0..50 {
        sleep_ms(100);
        back = order(*user_window, users)?;
        if back == Some(false) {
            break;
        }
    }
    check(
        "back on the user's screen, the window is behind the one they work in",
        users == 0 || back == Some(false),
        format!("above the user's {users}: {raised:?} then {back:?}"),
    );
    Ok(())
}
