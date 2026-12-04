//! #348's case: a real click in the Viewer on an app that opens a menu at
//! the pointer, placed by +[NSEvent mouseLocation]. The menu must open on
//! the display at the clicked point, and a real click on one of its items
//! must pick it. While the Viewer forwards clicks and the pointer stays on
//! your screen (ADR 0014), the menu opens where your pointer is; with
//! Viewer Passthrough (ADR 0029, `AGENTSCREEN_PROTO_PASSTHROUGH=1`) the
//! pointer is on the display, and the menu opens there.
//!
//!     AGENTSCREEN_INSTANCE=e2e AGENTSCREEN_PROTO_PASSTHROUGH=1 cargo e2e viewermenu
//!
//! Makes 1 display. Moves the real pointer: run it while you are away.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Rect, check, hid, instance, json, kill_ours, on_screen, our_binary, out, pad_app,
    passthrough_on, pid_of, probe, run, sleep_ms, start_test_app, stop_test_app, window_titled,
    windows_of,
};
use anyhow::{Context, Result};
use serde_json::Value;

const KEY: &str = "viewermenu";
const SIZE: (f64, f64) = (1280.0, 800.0);
/// The level macOS puts a pop-up menu's window at.
const MENU_LEVEL: i64 = 101;

fn main() -> ExitCode {
    if instance().is_none() {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        println!(
            "Viewer Passthrough is {} for this run",
            if passthrough_on() { "on" } else { "off" }
        );
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test();
        kill_ours(our_binary("Pad"));
        stop_test_app();
        result
    })
}

fn read(path: &std::path::Path) -> Value {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

fn point(v: &Value) -> Option<(f64, f64)> {
    Some((v[0].as_f64()?, v[1].as_f64()?))
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let made = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Viewer menu", "width": SIZE.0, "height": SIZE.1 }),
    )?;
    let id = made["displayId"].as_u64().context("display id")?;
    let state = out().join("padmenu.json");
    let _ = std::fs::remove_file(&state);
    let app = pad_app()?;
    control.call(
        "launchApp",
        json!({
            "sessionKey": KEY,
            "displayId": id,
            "app": app.to_str(),
            "environment": {
                "PAD_STATE": state.to_str(),
                "PAD_LOG": out().join("padmenu.log").to_str(),
                "PAD_MENU": "1",
            },
        }),
    )?;
    for _ in 0..50 {
        if read(&state)["frame"].is_array() {
            break;
        }
        sleep_ms(100);
    }
    let pad = window_titled(&control, KEY, id, "pad")?;
    control.call(
        "placeWindow",
        json!({
            "sessionKey": KEY,
            "displayId": id,
            "windowId": pad["windowId"],
            "x": 0, "y": 30, "width": SIZE.0, "height": SIZE.1 - 30.0,
        }),
    )?;
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(1200);
    let result = cases(&control, id, &state);
    println!(
        "the pad's log:\n{}",
        std::fs::read_to_string(out().join("padmenu.log")).unwrap_or_default()
    );
    // A menu still open closes on Escape before the display ends.
    let _ = hid(&["key", "53"]);
    let _ = control.call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }));
    result
}

fn cases(control: &Control, id: u64, state: &std::path::Path) -> Result<()> {
    let viewer = control.call("debugViewer", json!({}))?;
    let image: Rect = serde_json::from_value(viewer["image"].clone()).context("image")?;
    let display: Option<Rect> = probe(&["bounds", &id.to_string()])
        .ok()
        .map(|b| {
            b.split_whitespace()
                .filter_map(|v| v.parse::<f64>().ok())
                .collect::<Vec<_>>()
        })
        .and_then(|b| b.try_into().ok());
    let at = (400.0, 300.0);
    let p = on_screen(image, SIZE, at.0, at.1);
    hid(&["click", &p.0.to_string(), &p.1.to_string()])?;
    for _ in 0..20 {
        if read(state)["menus"].as_u64().unwrap_or(0) > 0 {
            break;
        }
        sleep_ms(100);
    }
    sleep_ms(300);
    let pad = read(state);
    let menu_at = point(&pad["menuAt"]);
    let expected = display.map(|d| (d[0] + at.0, d[1] + at.1));
    check(
        "a real click in the Viewer opens the pad's menu",
        pad["menus"].as_u64().unwrap_or(0) == 1,
        pad.to_string(),
    );
    check(
        "the menu opens at the clicked point on the display, where the pointer is",
        menu_at
            .zip(expected)
            .is_some_and(|(m, e)| (m.0 - e.0).abs() <= 2.0 && (m.1 - e.1).abs() <= 2.0),
        format!("menu at {menu_at:?}, expected {expected:?}"),
    );
    let pid = pid_of(&our_binary("Pad").to_string_lossy()).context("the pad's pid")?;
    let menu = windows_of(pid)
        .into_iter()
        .find(|w| w.layer == MENU_LEVEL)
        .context("the menu's window");
    let Ok(menu) = menu else {
        check(
            "the menu's window is on screen",
            false,
            "no window at the menu level",
        );
        return Ok(());
    };
    check(
        "the menu's window is on the display",
        display.is_some_and(|d| {
            menu.x >= d[0] && menu.y >= d[1] && menu.x < d[0] + d[2] && menu.y < d[1] + d[3]
        }),
        format!("menu {menu:?}, display {display:?}"),
    );
    // The first item, from the menu window's top-left corner.
    let item = (menu.x + menu.width / 2.0, menu.y + 16.0);
    let local = display
        .map(|d| (item.0 - d[0], item.1 - d[1]))
        .unwrap_or(item);
    let q = on_screen(image, SIZE, local.0, local.1);
    hid(&["click", &q.0.to_string(), &q.1.to_string()])?;
    for _ in 0..20 {
        if read(state)["picked"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
        {
            break;
        }
        sleep_ms(100);
    }
    let pad = read(state);
    check(
        "a real click in the Viewer on the menu's item picks it",
        pad["picked"].as_array().is_some_and(|p| !p.is_empty()),
        format!("picked {}, menu {menu:?}", pad["picked"]),
    );
    Ok(())
}
