//! A real click in the Dock brings a window home from the Transit Display
//! (ADR 0031). `transit` stands in for the click with `debugActivated`;
//! this script makes it with the real pointer, on the path the user's hand
//! takes: the Dock activates the app, macOS tells Agent Screen, and the
//! global monitor's note of the click makes it the user's gesture.
//!
//! On the user stand-in stage, a Field copy plays the user's window. With
//! the setting on, an agent takes it with the user's words and ends its
//! display: it waits on the Transit Display. A real click on Field's Dock
//! icon then brings it back to its old frame on the stage, and the
//! Transit Display closes. Nothing in Agent Screen activates or raises it.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e transitdock
//!
//! Moves your pointer to the Dock and clicks Field's icon once, so run it
//! only when you are away or ask for it. Makes 3 displays at most: the
//! stage, the agent's display and the Transit Display. Writes only the e2e
//! instance's `transit-e2e.json`, and puts it back.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, McpClient, Value, check, field_app, hid, instance, json, open_user_stage, probe, run,
    sh_lenient, sign_step, sleep_ms, start_test_app, stop_test_app, windows_of,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    let tag = format!("--transitdock-{}", std::process::id());
    run(|| {
        stop_test_app();
        let setting = transit_file();
        let had = std::fs::read_to_string(&setting).ok();
        let _ = std::fs::write(&setting, json!({ "on": false }).to_string());
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test(&tag));
        if let Ok(control) = Control::connect() {
            let _ = control.call("debugTransit", json!({ "on": false }));
        }
        sh_lenient("/usr/bin/pkill", &["-TERM", "-f", "--", &tag]);
        sleep_ms(500);
        stop_test_app();
        match had {
            Some(text) => {
                let _ = std::fs::write(&setting, text);
            }
            None => {
                let _ = std::fs::remove_file(&setting);
            }
        }
        result
    })
}

/// The e2e instance's Transit Display setting.
fn transit_file() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    std::path::Path::new(&home).join("Library/Application Support/Agent Screen/transit-e2e.json")
}

/// A display's bounds in global points.
fn bounds_of(display: u64) -> Result<[f64; 4]> {
    let b: Vec<f64> = probe(&["bounds", &display.to_string()])?
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    anyhow::ensure!(b.len() == 4, "no bounds for display {display}");
    Ok([b[0], b[1], b[2], b[3]])
}

/// Whether window `window` of `pid` has its center on display `display`.
fn on(pid: u32, window: u64, display: u64) -> bool {
    let Ok([x, y, w, h]) = bounds_of(display) else {
        return false;
    };
    windows_of(pid).into_iter().any(|f| {
        let (cx, cy) = (f.x + f.width / 2.0, f.y + f.height / 2.0);
        f.id == window && cx >= x && cy >= y && cx < x + w && cy < y + h
    })
}

fn frame(pid: u32, window: u64) -> Option<[f64; 4]> {
    windows_of(pid)
        .into_iter()
        .find(|f| f.id == window)
        .map(|f| [f.x, f.y, f.width, f.height])
}

fn same_frame(a: Option<[f64; 4]>, b: Option<[f64; 4]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 2.0),
        _ => false,
    }
}

fn within(seconds: u64, mut test: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        if test() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        sleep_ms(250);
    }
}

fn transit(control: &Control) -> Value {
    control
        .call("debugTransit", json!({}))
        .unwrap_or(Value::Null)
}

/// The middle of the Dock icon named `name`, in global points, as the
/// Dock's accessibility tree says.
fn dock_icon(name: &str) -> Option<(f64, f64)> {
    let script = format!(
        r#"import AppKit
let dock = NSRunningApplication.runningApplications(withBundleIdentifier: "com.apple.dock").first!
let app = AXUIElementCreateApplication(dock.processIdentifier)
func get(_ e: AXUIElement, _ a: String) -> AnyObject? {{ var v: AnyObject?; AXUIElementCopyAttributeValue(e, a as CFString, &v); return v }}
for list in (get(app, "AXChildren") as? [AXUIElement]) ?? [] {{
  for item in (get(list, "AXChildren") as? [AXUIElement]) ?? [] where (get(item, "AXTitle") as? String) == "{name}" {{
    var p = CGPoint.zero; var s = CGSize.zero
    AXValueGetValue(get(item, "AXPosition") as! AXValue, .cgPoint, &p)
    AXValueGetValue(get(item, "AXSize") as! AXValue, .cgSize, &s)
    print(p.x + s.width / 2, p.y + s.height / 2); exit(0)
  }}
}}"#
    );
    let out = sh_lenient("/usr/bin/swift", &["-e", &script]);
    let v: Vec<f64> = out
        .split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect();
    (v.len() == 2).then(|| (v[0], v[1]))
}

fn test(tag: &str) -> Result<()> {
    let stage = Control::connect()?;
    sign_step("opening the user stand-in stage / 打开模拟用户显示器");
    let stage_id = open_user_stage(&stage)?;
    let field = stage.call(
        "launchApp",
        json!({
            "displayId": stage_id, "app": field_app()?,
            "arguments": [format!("{tag}-user")],
            "environment": { "FIELD_DISPLAY": stage_id.to_string(), "FIELD_LIFETIME_MS": "120000" }
        }),
    )?;
    let pid = field["pid"].as_u64().context("Field's pid")? as u32;
    let window = field["window"]["windowId"]
        .as_u64()
        .context("Field's window")?;
    sleep_ms(1500);
    stage.call(
        "debugUserWindow",
        json!({ "displayId": stage_id, "windowId": window }),
    )?;
    let home = frame(pid, window);
    stage.call("debugTransit", json!({ "on": true }))?;

    sign_step("the agent's Handover goes to transit / 交出的窗口进入中转区");
    let client = McpClient::start(&[])?;
    let id = client
        .call(
            "create_display",
            json!({ "title": "Transit Dock", "width": 1280, "height": 800 }),
        )?
        .display_id()
        .context("create_display gave no display_id")?;
    let placed = client.tool(
        "place_window",
        json!({
            "display_id": id, "window_id": window,
            "user_instruction": "Take my Field window.", "timeout_seconds": 5
        }),
    )?;
    sleep_ms(800);
    check(
        "the agent takes Field with the user's words",
        !placed.is_error && on(pid, window, id),
        placed.text(),
    );
    client.call("end_display", json!({ "display_id": id }))?;
    let mut state = Value::Null;
    let waiting = within(8, || {
        state = transit(&stage);
        state["displayId"]
            .as_u64()
            .is_some_and(|t| on(pid, window, t))
    });
    check(
        "it waits on the Transit Display",
        waiting,
        state.to_string(),
    );
    client.close();

    sign_step("a real click on Field's Dock icon / 真实点击 Dock 中的 Field");
    let icon = dock_icon("Field").context("no Dock icon for Field")?;
    hid(&["click", &icon.0.to_string(), &icon.1.to_string()])?;
    let back = within(6, || on(pid, window, stage_id));
    check(
        "the click brings it back to its old frame on the stage",
        back && same_frame(frame(pid, window), home),
        format!("{:?} was {:?}, icon at {icon:?}", frame(pid, window), home),
    );
    let closed = within(6, || transit(&stage)["displayId"].is_null());
    check(
        "the Transit Display closes",
        closed,
        transit(&stage).to_string(),
    );
    let _ = stage.call("endDisplay", json!({ "displayId": stage_id }));
    Ok(())
}
