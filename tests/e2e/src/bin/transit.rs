//! Returned windows wait on the Transit Display (ADR 0031). On the user
//! stand-in stage, two Field copies play the user's windows. With the
//! setting on (`debugTransit`):
//!
//! 1. Session A takes the first with the user's words and ends its display:
//!    the window waits on the Transit Display, not on the stage, and one
//!    Transit Display exists.
//! 2. A's next display takes the second and ends: it joins the same Transit
//!    Display.
//! 3. `debugActivated` with `user: true`, as the user's Dock click: the
//!    first is back at its old frame on the stage.
//! 4. With `user: false`, as Agent Screen's own activation: the second
//!    stays. Nor does the user's typing in the app (`debugUserKey`) bring
//!    it home as the app activates itself (`observed: true`).
//! 5. In Auto, session B's place_window takes the second from transit as a
//!    user window, by the mode; with `window_access` `return` it goes to its
//!    old frame on the stage, the one from before the first Handover.
//! 6. The last window left: no Transit Display is left.
//! 7. A window back in transit goes home when the setting goes off.
//! 8. With the setting on again, a window in transit whose app quits
//!    leaves an empty Transit Display, which closes.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e transit
//!
//! Three displays at most at once: the stage, an agent's display and the
//! Transit Display; empty ones are reused as Spares. No real pointer or
//! keyboard input, and nothing shows on the user's screens. Writes only the
//! e2e instance's `autonomy-e2e.json` and `transit-e2e.json`, and puts
//! them back.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, McpClient, Value, check, field_app, instance, json, open_user_stage, probe,
    put_back_autonomy, run, set_autonomy_file, sh_lenient, sign_step, sleep_ms, start_test_app,
    stop_test_app, windows_of,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    let tag = format!("--transit-{}", std::process::id());
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
        let setting = transit_file();
        let had = std::fs::read_to_string(&setting).ok();
        let _ = std::fs::write(&setting, json!({ "on": false }).to_string());
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test(&tag));
        if let Ok(control) = Control::connect() {
            let _ = control.call("debugActivity", json!({ "clear": true }));
            let _ = control.call("debugShow", json!({ "surface": "autonomy-ask" }));
            let _ = control.call("debugTransit", json!({ "on": false }));
        }
        // Field goes before the app quits: a window left on a display the
        // quit removes would show on the user's screen until Field ends.
        sh_lenient("/usr/bin/pkill", &["-TERM", "-f", "--", &tag]);
        sleep_ms(500);
        stop_test_app();
        put_back_autonomy(before);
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

/// The window's frame now.
fn frame(pid: u32, window: u64) -> Option<[f64; 4]> {
    windows_of(pid)
        .into_iter()
        .find(|f| f.id == window)
        .map(|f| [f.x, f.y, f.width, f.height])
}

/// Whether two frames match within a couple of points.
fn same_frame(a: Option<[f64; 4]>, b: Option<[f64; 4]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 2.0),
        _ => false,
    }
}

/// Whether `test` turns true within `seconds`.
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

/// Whether the Transit Display lists `window`.
fn waits(state: &Value, window: u64) -> bool {
    state["windows"]
        .as_array()
        .is_some_and(|ws| ws.iter().any(|w| w["windowId"] == window))
}

/// Launch a Field copy on the stage and give it to the user: its pid and
/// window.
fn user_field(stage: &Control, stage_id: u64, tag: &str, name: &str) -> Result<(u32, u64)> {
    let field = stage.call(
        "launchApp",
        json!({
            "displayId": stage_id, "app": field_app()?,
            "arguments": [format!("{tag}-{name}")],
            "environment": { "FIELD_DISPLAY": stage_id.to_string(), "FIELD_LIFETIME_MS": "180000" }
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
    Ok((pid, window))
}

/// A new display for `client`.
fn display(client: &McpClient, title: &str) -> Result<u64> {
    client
        .call(
            "create_display",
            json!({ "title": title, "width": 1280, "height": 800 }),
        )?
        .display_id()
        .context("create_display gave no display_id")
}

/// `client` takes `window` onto `id` with the user's words.
fn take(client: &McpClient, id: u64, window: u64) -> Result<bool> {
    let placed = client.tool(
        "place_window",
        json!({
            "display_id": id, "window_id": window,
            "user_instruction": "Take my Field window.", "timeout_seconds": 5
        }),
    )?;
    Ok(!placed.is_error)
}

fn test(tag: &str) -> Result<()> {
    let stage = Control::connect()?;
    sign_step("opening the user stand-in stage / 打开模拟用户显示器");
    let stage_id = open_user_stage(&stage)?;
    let (pid1, w1) = user_field(&stage, stage_id, tag, "one")?;
    let (pid2, w2) = user_field(&stage, stage_id, tag, "two")?;
    let home1 = frame(pid1, w1);
    let home2 = frame(pid2, w2);
    let state = stage.call("debugTransit", json!({ "on": true }))?;
    check(
        "the setting turns on, with no Transit Display yet",
        state["on"] == true && state["displayId"].is_null(),
        state.to_string(),
    );

    sign_step("1: a Handover waits in transit / 交出的窗口进入中转区");
    let a = McpClient::start(&[(
        "CLAUDE_CODE_SESSION_ID",
        &format!("transit-a-{}", std::process::id()),
    )])?;
    let a1 = display(&a, "Transit A")?;
    let took = take(&a, a1, w1)?;
    sleep_ms(800);
    check(
        "A takes the first Field with the user's words",
        took && on(pid1, w1, a1),
        format!("{:?}", frame(pid1, w1)),
    );
    a.call("end_display", json!({ "display_id": a1 }))?;
    let mut state = Value::Null;
    let waiting = within(8, || {
        state = transit(&stage);
        waits(&state, w1) && state["displayId"].as_u64().is_some_and(|t| on(pid1, w1, t))
    });
    check(
        "end_display sends it to the Transit Display",
        waiting,
        state.to_string(),
    );
    let t = state["displayId"].as_u64().unwrap_or(0);
    check(
        "it isn't back on the stage",
        !on(pid1, w1, stage_id),
        format!("{:?}", frame(pid1, w1)),
    );
    check(
        "Peek and the menu call it Transit (1)",
        state["label"] == "Transit (1)",
        state.to_string(),
    );

    sign_step("2: a second return joins it / 第二个窗口进入同一中转区");
    let a2 = display(&a, "Transit A again")?;
    let took = take(&a, a2, w2)?;
    sleep_ms(800);
    check(
        "A's next display takes the second Field",
        took && on(pid2, w2, a2),
        format!("{:?}", frame(pid2, w2)),
    );
    a.call("end_display", json!({ "display_id": a2 }))?;
    let joined = within(8, || {
        state = transit(&stage);
        waits(&state, w2) && on(pid2, w2, t)
    });
    check(
        "the second waits on the same Transit Display",
        joined && state["displayId"] == t && state["windows"].as_array().map(Vec::len) == Some(2),
        state.to_string(),
    );
    a.close();

    sign_step("3: the user's activation brings it home / 用户激活后窗口回家");
    let sent = stage.call("debugActivated", json!({ "pid": pid1, "user": true }))?;
    let home = within(6, || on(pid1, w1, stage_id));
    check(
        "the user's Dock click sends the first window home",
        sent["transit"]
            .as_array()
            .is_some_and(|l| l.iter().any(|w| *w == w1))
            && home,
        format!("{sent} {:?}", frame(pid1, w1)),
    );
    check(
        "it is at its old frame",
        same_frame(frame(pid1, w1), home1),
        format!("{:?} was {:?}", frame(pid1, w1), home1),
    );
    check(
        "it left the Transit Display's list",
        !waits(&transit(&stage), w1),
        transit(&stage).to_string(),
    );

    sign_step("4: Agent Screen's own activation moves nothing / 程序自身激活不移动");
    let sent = stage.call("debugActivated", json!({ "pid": pid2, "user": false }))?;
    sleep_ms(800);
    check(
        "an activation that isn't the user's leaves the second in transit",
        sent["transit"].as_array().is_some_and(Vec::is_empty) && on(pid2, w2, t),
        format!("{sent} {:?}", frame(pid2, w2)),
    );

    stage.call("debugUserKey", json!({ "pid": pid2 }))?;
    let sent = stage.call("debugActivated", json!({ "pid": pid2, "observed": true }))?;
    sleep_ms(800);
    check(
        "typing in the app as it activates itself leaves the second in transit",
        sent["front"] == "Unknown"
            && sent["transit"].as_array().is_some_and(Vec::is_empty)
            && on(pid2, w2, t),
        format!("{sent} {:?}", frame(pid2, w2)),
    );

    sign_step("5: Auto takes it from transit / 自动模式从中转区取走");
    stage.call("debugActivity", json!({ "clear": true }))?;
    stage.call("debugActivity", json!({ "idleMs": 9000 }))?;
    stage.call("debugShow", json!({ "surface": "autonomy-auto" }))?;
    let b = McpClient::start(&[(
        "CLAUDE_CODE_SESSION_ID",
        &format!("transit-b-{}", std::process::id()),
    )])?;
    let b1 = display(&b, "Transit B")?;
    let placed = b.tool(
        "place_window",
        json!({ "display_id": b1, "window_id": w2, "timeout_seconds": 5 }),
    )?;
    sleep_ms(800);
    check(
        "B's place_window takes it by the mode, as a user window",
        !placed.is_error && placed.get("authority") == "mode" && on(pid2, w2, b1),
        placed.text(),
    );

    sign_step("6: the last window left / 最后一个窗口离开");
    let gone = within(6, || transit(&stage)["displayId"].is_null());
    check(
        "no Transit Display is left",
        gone,
        transit(&stage).to_string(),
    );
    let returned = b.tool(
        "window_access",
        json!({
            "display_id": b1, "action": "return", "window_id": w2,
            "user_instruction": "Give my Field window back."
        }),
    )?;
    let back = within(6, || on(pid2, w2, stage_id));
    check(
        "window_access return sends it straight home, to its frame from before the first Handover",
        !returned.is_error && back && same_frame(frame(pid2, w2), home2),
        format!("{} {:?} was {:?}", returned.text(), frame(pid2, w2), home2),
    );
    check(
        "a return the user asked for adds no Transit Display",
        transit(&stage)["displayId"].is_null(),
        transit(&stage).to_string(),
    );

    sign_step("7: setting off sends it home / 关闭设置后窗口回家");
    stage.call("debugShow", json!({ "surface": "autonomy-ask" }))?;
    let took = take(&b, b1, w1)?;
    sleep_ms(800);
    check(
        "B takes the first Field with the user's words",
        took && on(pid1, w1, b1),
        format!("{:?}", frame(pid1, w1)),
    );
    b.call("end_display", json!({ "display_id": b1 }))?;
    let waiting = within(8, || {
        state = transit(&stage);
        waits(&state, w1)
    });
    check("it waits in transit again", waiting, state.to_string());
    let off = stage.call("debugTransit", json!({ "on": false }))?;
    let home = within(6, || on(pid1, w1, stage_id));
    check(
        "turning the setting off sends it home",
        off["on"] == false && home && same_frame(frame(pid1, w1), home1),
        format!("{off} {:?}", frame(pid1, w1)),
    );
    let closed = within(6, || transit(&stage)["displayId"].is_null());
    check(
        "and the Transit Display closes",
        closed,
        transit(&stage).to_string(),
    );

    sign_step("8: its app quits in transit / 中转区里的 app 退出");
    stage.call("debugTransit", json!({ "on": true }))?;
    let b2 = display(&b, "Transit B again")?;
    let took = take(&b, b2, w1)?;
    sleep_ms(800);
    check(
        "B's next display takes the first Field",
        took && on(pid1, w1, b2),
        format!("{:?}", frame(pid1, w1)),
    );
    b.call("end_display", json!({ "display_id": b2 }))?;
    let waiting = within(8, || {
        state = transit(&stage);
        waits(&state, w1)
    });
    check("it waits in transit", waiting, state.to_string());
    sh_lenient(
        "/usr/bin/pkill",
        &["-TERM", "-f", "--", &format!("{tag}-one")],
    );
    let closed = within(10, || transit(&stage)["displayId"].is_null());
    check(
        "the app quits, and the empty Transit Display closes",
        closed,
        transit(&stage).to_string(),
    );
    b.close();
    let _ = stage.call("endDisplay", json!({ "displayId": stage_id }));
    Ok(())
}
