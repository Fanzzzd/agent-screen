//! A window the agent places goes above its app's other windows on the
//! display, and a handed-over app's late child window follows its click
//! (issue #342). On v0.1.46 a WeChat image viewer opened behind the main
//! window, and `place_window` answered placed while leaving it there,
//! readable only through get_window_state.
//!
//! - Login, launched on the agent's display, has two windows, "login" and
//!   "other", which overlap there. `placeWindow` on the one behind, with a
//!   frame, puts it in front of the other, as the window server's order
//!   (`probe windows`) says; on the other, already on the display and with
//!   no frame, puts that one back in front. The user's front app stays the
//!   same throughout and Login never comes to the front.
//! - ChildWindow starts on a stand-in for the user's screen, the user's
//!   "Main" window is handed over with their words, and the agent clicks
//!   it. ChildWindow opens "Child 1" 2 s later, on the main screen: inside
//!   ADR 0007's 3 s, with only the agent acting, it is the agent's and
//!   comes to the display. Placed, it goes in front of "Main".
//! - Another session asks for a display 2.5 s after that click, once the
//!   child shows. Making it changes the displays and keeps Agent Screen's
//!   main thread busy through the end of the 3 s: the child still comes to
//!   the display.
//!
//! Every move goes through the control methods agents use (`placeWindow`,
//! `click`, `settle`, `createDisplay`), no debug hook. The app never counts
//! you idle here (AGENTSCREEN_IDLE_SECS), so the idle tidy makes no spare
//! and the other session's display is the only display change.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e placefront
//!
//! Makes 3 displays: the agent's, the stage and the other session's.
//! ChildWindow's child shows on your main screen for up to 3 s. No real
//! pointer or keyboard input.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, allow_on_your_screen, check, child_window_app, instance, json, kill_ours, login_app,
    open_user_stage, our_binary, probe, run, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

const KEY: &str = "placefront";
/// The session whose new display changes the displays after the click.
const OTHER: &str = "placefront-other";
/// How long after the click the other session asks for its display: after
/// the child shows, 2 s in, and early enough that making the display keeps
/// the app busy as the click's 3 s end.
const CHANGE_AFTER: Duration = Duration::from_millis(2500);

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        allow_on_your_screen(
            "ChildWindow",
            4000,
            "its child window opens on the main screen, as an app that centers a new window does, before Agent Screen brings it to the display",
        );
        start_test_app(&[
            ("AGENTSCREEN_LANG", "en"),
            ("AGENTSCREEN_IDLE_SECS", "1000000"),
        ])?;
        let result = test();
        kill_ours(our_binary("Login"));
        kill_ours(our_binary("ChildWindow"));
        sleep_ms(500);
        stop_test_app();
        result
    })
}

/// `pid`'s normal windows, front to back, as the window server orders
/// them.
fn order(pid: u64) -> Vec<u64> {
    probe(&["windows", &pid.to_string()])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|w| w["layer"] == 0)
        .filter_map(|w| w["id"].as_u64())
        .collect()
}

/// The window on display `id` whose title starts with `prefix`.
fn titled(control: &Control, key: Option<&str>, id: u64, prefix: &str) -> Option<Value> {
    let mut params = json!({ "displayId": id });
    if let Some(key) = key {
        params["sessionKey"] = json!(key);
    }
    let listed = control.call("listWindows", params).ok()?;
    listed["windows"].as_array()?.iter().find_map(|w| {
        w["title"]
            .as_str()
            .is_some_and(|t| t.starts_with(prefix))
            .then(|| w.clone())
    })
}

fn front_pid() -> String {
    probe(&["frontpid"]).unwrap_or_default().trim().to_string()
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let front = front_pid();
    let made = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Place front", "width": 1280, "height": 800 }),
    )?;
    let id = made["displayId"].as_u64().context("displayId")?;
    let result = stacking(&control, id, &front).and_then(|()| child(&control, id, &front));
    let _ = control.call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }));
    result
}

/// Login's two windows on the display: each placement puts the placed
/// one in front of the other.
fn stacking(control: &Control, id: u64, front: &str) -> Result<()> {
    let login = login_app()?;
    let launched = control.call(
        "launchApp",
        json!({ "sessionKey": KEY, "displayId": id, "app": login.to_str() }),
    )?;
    let pid = launched["pid"].as_u64().context("Login's pid")?;
    sleep_ms(1500);
    let window_id = |prefix: &str| -> Result<u64> {
        titled(control, Some(KEY), id, prefix)
            .and_then(|w| w["windowId"].as_u64())
            .with_context(|| format!("no {prefix:?} window on the display"))
    };
    let (login_id, other_id) = (window_id("login")?, window_id("other")?);
    let before = order(pid);
    ensure!(
        before.len() == 2,
        "setup: Login shows {before:?}, not its two windows"
    );
    // The one behind first, with a frame that keeps both overlapping.
    let (back, ahead) = if before[0] == login_id {
        (other_id, login_id)
    } else {
        (login_id, other_id)
    };
    let placed = control.call(
        "placeWindow",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": back,
                "x": 300, "y": 200, "width": 360, "height": 220 }),
    );
    sleep_ms(300);
    let now = order(pid);
    check(
        "placed with a frame, the window behind goes in front of its app's other window",
        placed.is_ok() && now.first() == Some(&back),
        format!("{before:?} -> {now:?}, {placed:?}"),
    );
    // Already on the display, no frame: still brought to the front.
    let placed = control.call(
        "placeWindow",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": ahead }),
    );
    sleep_ms(300);
    let again = order(pid);
    check(
        "placed again with no frame, a window already on the display comes back in front",
        placed.is_ok() && again.first() == Some(&ahead),
        format!("{now:?} -> {again:?}, {placed:?}"),
    );
    let after = front_pid();
    check(
        "the user's front app stays the same, and Login never comes to the front",
        after == front && after != pid.to_string(),
        format!("{front} -> {after}, Login {pid}"),
    );
    kill_ours(our_binary("Login"));
    Ok(())
}

/// The other session's display, made while the click's 3 s run.
struct Change {
    /// Kept open, so the display stays the session's until the script ends.
    _control: Control,
    id: u64,
    /// From the click to the request for the display, and to its answer.
    asked: Duration,
    made: Duration,
}

/// Have another session ask for a display `CHANGE_AFTER` after the click.
fn change_displays(clicked: Instant) -> std::thread::JoinHandle<Result<Change>> {
    std::thread::spawn(move || {
        let control = Control::connect()?;
        std::thread::sleep(CHANGE_AFTER.saturating_sub(clicked.elapsed()));
        let asked = clicked.elapsed();
        let made = control.call(
            "createDisplay",
            json!({ "sessionKey": OTHER, "title": "Place front, another session",
                    "width": 1280, "height": 800 }),
        )?;
        Ok(Change {
            id: made["displayId"].as_u64().context("the other displayId")?,
            asked,
            made: clicked.elapsed(),
            _control: control,
        })
    })
}

/// A handed-over app's window opens a child window 2 s after the agent's
/// click, and the displays change before the click's 3 s end: it comes to
/// the display, and placed, it is in front.
fn child(control: &Control, id: u64, front: &str) -> Result<()> {
    let stage_id = open_user_stage(control)?;
    let result = child_on(control, id, stage_id, front);
    let _ = control.call("endDisplay", json!({ "displayId": stage_id }));
    result
}

fn child_on(control: &Control, id: u64, stage_id: u64, front: &str) -> Result<()> {
    let app = child_window_app()?;
    let launched = control.call(
        "launchApp",
        json!({ "displayId": stage_id, "app": app.to_str(),
                "environment": { "CHILD_DELAY_MS": "2000" } }),
    )?;
    let pid = launched["pid"].as_u64().context("ChildWindow's pid")?;
    sleep_ms(1500);
    let main_id = titled(control, None, stage_id, "Main")
        .and_then(|w| w["windowId"].as_u64())
        .context("no Main window on the stage")?;
    control.call(
        "debugUserWindow",
        json!({ "displayId": stage_id, "windowId": main_id }),
    )?;
    let taken = control.call(
        "placeWindow",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": main_id,
                "userInstruction": "Take my ChildWindow window.", "timeoutSeconds": 5 }),
    );
    ensure!(taken.is_ok(), "handing over Main: {taken:?}");
    sleep_ms(800);
    let main = titled(control, Some(KEY), id, "Main").context("Main isn't on the display")?;
    check(
        "the user's Main window is a Handover on the display",
        main["origin"] == "handedOver",
        main.to_string(),
    );
    let f = |k: &str| main[k].as_f64().unwrap_or(0.0);
    let (x, y) = (
        f("x") + f("width") / 2.0,
        f("y") + 28.0 + (f("height") - 28.0) / 2.0,
    );
    let clicked = Instant::now();
    let change = change_displays(clicked);
    control.call(
        "click",
        json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y }),
    )?;
    // As computer does after a click: wait for the display to settle and
    // hear of strays.
    let settled = control.call(
        "settle",
        json!({ "sessionKey": KEY, "displayId": id, "news": true }),
    )?;
    let change = change
        .join()
        .map_err(|_| anyhow::anyhow!("the other session's thread panicked"))?
        .context("the other session's display")?;
    // The last look comes as the click's 3 s end, or once the main thread
    // is free again after the display change, and then the window moves.
    while titled(control, Some(KEY), id, "Child 1").is_none()
        && clicked.elapsed() < Duration::from_secs(7)
    {
        sleep_ms(250);
    }
    sleep_ms(800);
    let result = child_shown(control, id, pid, front, &settled, &change);
    let _ = control.call(
        "endDisplay",
        json!({ "sessionKey": OTHER, "displayId": change.id }),
    );
    result
}

fn child_shown(
    control: &Control,
    id: u64,
    pid: u64,
    front: &str,
    settled: &Value,
    change: &Change,
) -> Result<()> {
    ensure!(
        change.asked < Duration::from_millis(2900),
        "setup: the other session asked for its display {} ms after the click, too late to change the displays inside its 3 s",
        change.asked.as_millis()
    );
    let child = titled(control, Some(KEY), id, "Child 1");
    let clicks = titled(control, Some(KEY), id, "Main")
        .and_then(|w| w["title"].as_str().map(str::to_string))
        .unwrap_or_default();
    check(
        "the child window the agent's click opened 2 s later comes to the display, though the displays changed before the click's 3 s ended",
        child.is_some(),
        format!(
            "{clicks:?}, child {child:?}, settle {settled}; display {} asked for {} ms after the click, made by {} ms",
            change.id,
            change.asked.as_millis(),
            change.made.as_millis()
        ),
    );
    let Some(child) = child else {
        return Ok(());
    };
    let child_id = child["windowId"].as_u64().context("child's id")?;
    // Behind Main, as an app may put it, then placed over it.
    let main = titled(control, Some(KEY), id, "Main").context("Main left the display")?;
    let placed = control.call(
        "placeWindow",
        json!({ "sessionKey": KEY, "displayId": id, "windowId": child_id,
                "x": main["x"], "y": main["y"], "width": 360, "height": 240 }),
    );
    sleep_ms(300);
    let now = order(pid);
    check(
        "placed over Main, the child window is in front of it",
        placed.is_ok() && now.first() == Some(&child_id),
        format!("{now:?}, {placed:?}"),
    );
    let after = front_pid();
    check(
        "the user's front app stays the same, and ChildWindow never comes to the front",
        after == front && after != pid.to_string(),
        format!("{front} -> {after}, ChildWindow {pid}"),
    );
    Ok(())
}
