//! A window on an Agent Display no session holds is the user's: `place_window`
//! takes it or asks for it on the card, and never sends the agent to the
//! user (ADR 0017, 2026-12-11). The owner made "Agent Screen 1" with the
//! Peek plus button and kept `WeChat` there. Every later `place_window`
//! answered "its windows on screen are on Agent Screen 1, which isn't
//! yours. Ask the user to bring one to their screen", in YOLO too, and the
//! agent reported the window closed.
//!
//! The script makes a display the way Peek's + does (`debugShow create`),
//! opens Field on a user stand-in stage, gives it to the user and has Field
//! move its window onto that display. From a new MCP session:
//!
//! - a call naming that display says `place_window` takes or asks for its
//!   windows, not that another session has it;
//! - in Ask, `place_window` opens the card (the icon counts it), and Hand Over
//!   moves the window as a Handover;
//! - ending the display sends the window back to the display it came from;
//! - in YOLO, `place_window` takes it at once as the mode's Handover.
//!
//! Run it:
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e unheldwindow
//!
//! Makes 3 displays: the stage, the user's display and the agent's, which a
//! second agent display reuses as a spare. The card shows under the menu
//! bar icon of the e2e instance. Writes only the e2e instance's autonomy
//! setting, and puts it back.

use std::process::ExitCode;
use std::time::Instant;

use agent_screen_tests::{
    Control, McpClient, ToolResult, check, field_app, instance, json, open_user_stage, probe,
    put_back_autonomy, run, set_autonomy_file, sh_lenient, sign_step, sleep_ms, start_test_app,
    stop_test_app, windows_of,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        check(
            "runs on the e2e instance",
            false,
            "run with AGENTSCREEN_INSTANCE=e2e",
        );
        return ExitCode::FAILURE;
    }
    run(|| {
        // A fresh instance reads the setting at launch.
        stop_test_app();
        let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
        let mut pid = None;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test(&mut pid));
        if let Ok(control) = Control::connect() {
            control
                .call("debugShow", json!({ "surface": "autonomy-ask" }))
                .ok();
        }
        if let Some(pid) = pid {
            sh_lenient("/bin/kill", &["-TERM", &pid.to_string()]);
        }
        stop_test_app();
        put_back_autonomy(before);
        result
    })
}

/// The active Agent Screen displays.
fn agent_ids() -> Result<Vec<u64>> {
    Ok(probe(&["agentids"])?
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect())
}

/// A display made as Peek's + makes one: no session holds it.
fn make_unheld(control: &Control) -> Result<u64> {
    let before = agent_ids()?;
    control.call("debugShow", json!({ "surface": "create" }))?;
    let start = Instant::now();
    while start.elapsed().as_secs() < 15 {
        if let Some(id) = agent_ids()?.into_iter().find(|id| !before.contains(id)) {
            sleep_ms(1500);
            return Ok(id);
        }
        sleep_ms(200);
    }
    anyhow::bail!("Peek's + made no display")
}

/// Whether Field's window `window` of `pid` has its middle on display `id`.
fn on(pid: u64, window: u64, id: u64) -> Result<bool> {
    let bounds: Vec<f64> = probe(&["bounds", &id.to_string()])?
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    let [x, y, w, h] = bounds[..] else {
        anyhow::bail!("no bounds for display {id}");
    };
    Ok(windows_of(u32::try_from(pid).unwrap_or(u32::MAX))
        .iter()
        .any(|f| {
            let (mx, my) = (f.x + f.width / 2.0, f.y + f.height / 2.0);
            f.id == window && mx >= x && mx < x + w && my >= y && my < y + h
        }))
}

fn wait_on(pid: u64, window: u64, id: u64, ms: u64) -> Result<bool> {
    let start = Instant::now();
    while start.elapsed().as_millis() < u128::from(ms) {
        if on(pid, window, id)? {
            return Ok(true);
        }
        sleep_ms(200);
    }
    Ok(false)
}

fn by_mode(placed: &ToolResult) -> bool {
    !placed.is_error && placed.get("authority") == "mode"
}

fn test(field_pid: &mut Option<u64>) -> Result<()> {
    let stage = Control::connect()?;
    let field = field_app()?;
    sign_step("a display made with Peek's + / 用 + 新建显示器");
    let stage_id = open_user_stage(&stage)?;
    let unheld = make_unheld(&stage)?;

    sign_step("Field moves onto it / Field 移到该显示器");
    let launched = stage.call(
        "launchApp",
        json!({
            "displayId": stage_id, "app": field,
            "arguments": [format!("--unheldwindow-{}", std::process::id())],
            "environment": {
                "FIELD_DISPLAY": stage_id.to_string(),
                "FIELD_MOVE_DISPLAY": unheld.to_string(),
                "FIELD_LIFETIME_MS": "120000",
            }
        }),
    )?;
    let pid = launched["pid"].as_u64().context("Field's pid")?;
    *field_pid = Some(pid);
    let window = launched["window"]["windowId"]
        .as_u64()
        .context("Field's window")?;
    sleep_ms(2000);
    stage.call(
        "debugUserWindow",
        json!({ "displayId": stage_id, "windowId": window }),
    )?;
    sh_lenient("/bin/kill", &["-USR1", &pid.to_string()]);
    check(
        "Field's window is on the display no session holds",
        wait_on(pid, window, unheld, 3000)?,
        format!("{:?}", windows_of(u32::try_from(pid).unwrap_or(u32::MAX))),
    );

    let client = McpClient::start(&[])?;
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;

    sign_step("a call naming that display / 指向该显示器的调用");
    let listed = client.tool("list_windows", json!({ "display_id": unheld }))?;
    check(
        "it says place_window takes or asks for its windows, not that a session has it",
        listed.is_error
            && listed.text().contains("place_window")
            && listed.text().contains("no agent session uses")
            && !listed.text().contains("belongs to another session"),
        listed.text(),
    );

    sign_step("Ask: place_window opens the card / 询问：弹出卡片");
    let asking = client.begin(
        "place_window",
        json!({ "display_id": id, "app": "Field", "timeout_seconds": 30 }),
    )?;
    sleep_ms(1500);
    let icon = stage.call("debugIcon", json!({}))?;
    check(
        "the request is a card the icon counts",
        icon["askingCount"] == 1,
        icon.to_string(),
    );
    let answered = stage.call(
        "debugAnswerWindow",
        json!({ "displayId": id, "give": true }),
    )?;
    let placed = asking.wait()?;
    check(
        "Hand Over moves it, with no word of asking the user",
        answered["answered"] == true
            && !placed.is_error
            && !placed.text().contains("Ask the user")
            && wait_on(pid, window, id, 3000)?,
        format!("{answered} {}", placed.text()),
    );

    sign_step("ending the display returns it there / 结束后窗口回到原显示器");
    client.call("end_display", json!({ "display_id": id }))?;
    check(
        "the window goes back to the display it came from",
        wait_on(pid, window, unheld, 5000)?,
        format!("{:?}", windows_of(u32::try_from(pid).unwrap_or(u32::MAX))),
    );

    sign_step("YOLO takes it at once / YOLO 立即取用");
    stage.call("debugShow", json!({ "surface": "autonomy-yolo" }))?;
    stage.call("debugShow", json!({ "surface": "autonomy-yolo-confirm" }))?;
    let state = stage.call("debugAutonomy", json!({}))?;
    check(
        "YOLO is on",
        state["mode"] == "yolo",
        state["mode"].to_string(),
    );
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;
    let started = Instant::now();
    let placed = client.tool(
        "place_window",
        json!({ "display_id": id, "app": "Field", "timeout_seconds": 10 }),
    )?;
    let icon = stage.call("debugIcon", json!({}))?;
    check(
        "YOLO takes it as the mode's Handover, with no card",
        by_mode(&placed) && icon["askingCount"] == 0 && started.elapsed().as_secs() < 5,
        format!(
            "{} ms {} {icon}",
            started.elapsed().as_millis(),
            placed.text()
        ),
    );
    check(
        "it is on the agent's display",
        wait_on(pid, window, id, 3000)?,
        format!("{:?}", windows_of(u32::try_from(pid).unwrap_or(u32::MAX))),
    );
    stage.call("debugShow", json!({ "surface": "autonomy-ask" }))?;
    sh_lenient("/bin/kill", &["-TERM", &pid.to_string()]);
    *field_pid = None;
    sleep_ms(500);
    client.call("end_display", json!({ "display_id": id }))?;
    stage.call("endDisplay", json!({ "displayId": stage_id }))?;
    client.close();
    Ok(())
}
