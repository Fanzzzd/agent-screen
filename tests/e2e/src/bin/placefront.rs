//! A window the agent places goes above its app's other windows on the
//! display, and a handed-over app's late child window follows its click
//! (issue #342). On v0.1.46 a WeChat image viewer opened behind the main
//! window, and `place_window` answered placed while leaving it there,
//! readable only through `get_window_state`.
//!
//! - Login, launched on the agent's display, has two windows, "login" and
//!   "other", which overlap there. `placeWindow` on the one behind, with a
//!   frame, puts it in front of the other, as the window server's order
//!   (`probe windows`) says; on the other, already on the display and with
//!   no frame, puts that one back in front. The user's front app stays the
//!   same throughout and Login never comes to the front.
//! - `ChildWindow` starts on a stand-in for the user's screen, the user's
//!   "Main" window is handed over with their words, and the agent clicks
//!   it. `ChildWindow` opens "Child 1" 2 s later, on the main screen: inside
//!   ADR 0007's 3 s, with only the agent acting, it is the agent's and
//!   comes to the display. Placed, it goes in front of "Main".
//! - Another session asks for a display 2.3 s after that click, as the
//!   child shows. Making it changes the displays and keeps Agent Screen's
//!   main thread busy through the end of the 3 s: the child still comes to
//!   the display.
//! - That the main thread was that late is checked, not assumed, since a
//!   run where it was free proves nothing. The app's log says when each
//!   look after the click came and what it found: no look inside the 3 s
//!   found the child, so none took it before the displays changed, and
//!   the look that took it came after them. And a request sent before
//!   2.9 s after the click, when Agent Screen used to read the window ids
//!   from the main thread for the last time, was answered only after the
//!   3 s: that reading would have counted for nothing.
//!
//! Every move goes through the control methods agents use (`placeWindow`,
//! `click`, `settle`, `createDisplay`), no debug hook; `debugStreams` only
//! times the main thread. The app never counts you idle here
//! (`AGENTSCREEN_IDLE_SECS`), so the idle tidy makes no spare and the other
//! session's display is the only display change.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e placefront
//!
//! Makes 3 displays: the agent's, the stage and the other session's.
//! `ChildWindow`'s child shows on your main screen for up to 3 s. No real
//! pointer or keyboard input.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, allow_on_your_screen, check, child_window_app, e2e_eprintln, instance, json,
    kill_ours, login_app, open_user_stage, our_binary, out, probe, run, sleep_ms, start_test_app,
    stop_test_app,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

const KEY: &str = "placefront";
/// The session whose new display changes the displays after the click.
const OTHER: &str = "placefront-other";
/// How long after the click the other session asks for its display. The
/// app's main thread then goes busy 0.1 to 0.4 s later, for 0.8 to 1.5 s:
/// asked 2.3 s in, it is busy from before 2.9 s until after the 3 s.
/// Asked 2.5 s in, it was once still free at 2.9 s.
const CHANGE_AFTER: Duration = Duration::from_millis(2300);
/// ADR 0007's 3 s after an action, and when in them Agent Screen used to
/// read the window ids for the last time, from the main thread.
const ACTION_WINDOW: Duration = Duration::from_millis(3000);
const OLD_READING: Duration = Duration::from_millis(2900);

/// The test app's own log, where each look that finds a new window says
/// when it came. `E2E_LOG` names another file for it.
fn app_log() -> PathBuf {
    std::env::var_os("E2E_LOG").map_or_else(|| out().join("placefront-app.log"), PathBuf::from)
}

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    // SAFETY: set before any thread starts.
    unsafe { std::env::set_var("E2E_LOG", app_log()) };
    run(|| {
        allow_on_your_screen(
            "ChildWindow",
            4000,
            "its child window opens on the main screen, as an app that centers a new window does, before Agent Screen brings it to the display",
        );
        // A fresh instance: one left running would be used as it is, with
        // neither this log nor this idle time.
        stop_test_app();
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
    control
        .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
        .ok();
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

/// The app's main thread from before the displays change until after the
/// click's 3 s: when each request to it was sent and answered, from the
/// click. `debugStreams` only reads what the main thread holds, so its
/// answer takes as long as that thread is busy.
fn time_main_thread(
    clicked: Instant,
) -> std::thread::JoinHandle<Result<Vec<(Duration, Duration)>>> {
    std::thread::spawn(move || {
        let control = Control::connect()?;
        std::thread::sleep(
            CHANGE_AFTER
                .saturating_sub(Duration::from_millis(200))
                .saturating_sub(clicked.elapsed()),
        );
        let mut turns = Vec::new();
        while clicked.elapsed() < ACTION_WINDOW + Duration::from_millis(300) {
            let sent = clicked.elapsed();
            control.call("debugStreams", json!({}))?;
            turns.push((sent, clicked.elapsed()));
            sleep_ms(20);
        }
        Ok(turns)
    })
}

/// A look after an action on a display that found new windows, as the
/// app's log tells it: how long after the action it came, the new windows
/// on screen, and those seen within the action's 3 s.
struct Look {
    after: Duration,
    new: Vec<u64>,
    in_time: Vec<u64>,
}

/// The looks on display `id` in the app's log.
fn looks(log: &str, id: u64) -> Vec<Look> {
    let ids = |list: &str| -> Vec<u64> {
        let inside = list.split_once('[').map_or("", |(_, rest)| rest);
        let inside = inside.split_once(']').map_or(inside, |(ids, _)| ids);
        inside
            .split(',')
            .filter_map(|n| n.trim().parse().ok())
            .collect()
    };
    let mark = format!("late window: display {id} looked ");
    log.lines()
        .filter_map(|l| l.split_once(mark.as_str()))
        .filter_map(|(_, rest)| {
            let (ms, rest) = rest.split_once(" ms after its action: new on screen ")?;
            let (new, in_time) = rest.split_once(", seen within ")?;
            Some(Look {
                after: Duration::from_millis(ms.parse().ok()?),
                new: ids(new),
                in_time: ids(in_time),
            })
        })
        .collect()
}

/// A handed-over app's window opens a child window 2 s after the agent's
/// click, and the displays change before the click's 3 s end: it comes to
/// the display, and placed, it is in front.
fn child(control: &Control, id: u64, front: &str) -> Result<()> {
    let stage_id = open_user_stage(control)?;
    let result = child_on(control, id, stage_id, front);
    control
        .call("endDisplay", json!({ "displayId": stage_id }))
        .ok();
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
    let turns = time_main_thread(clicked);
    control.call(
        "click",
        json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y }),
    )?;
    // The app's action began between the request and its answer.
    let answered = clicked.elapsed();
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
    let turns = turns
        .join()
        .map_err(|_| anyhow::anyhow!("the thread timing the main thread panicked"))?
        .context("timing the app's main thread")?;
    let late = Late { answered, turns };
    let result = child_shown(control, id, pid, front, &settled, &change, &late);
    control
        .call(
            "endDisplay",
            json!({ "sessionKey": OTHER, "displayId": change.id }),
        )
        .ok();
    result
}

/// What says the main thread was late for the click's 3 s.
struct Late {
    /// From the click's request to its answer: the action began between.
    answered: Duration,
    /// When each request to the main thread was sent and answered.
    turns: Vec<(Duration, Duration)>,
}

/// The run is the case this script is for: main-thread code alone would
/// have left the child on the user's screen.
fn late_for_the_3_s(id: u64, child_id: u64, late: &Late) {
    let log = String::from_utf8_lossy(&std::fs::read(app_log()).unwrap_or_default()).to_string();
    let with_child: Vec<Look> = looks(&log, id)
        .into_iter()
        .filter(|l| l.new.contains(&child_id))
        .collect();
    let told: Vec<String> = with_child
        .iter()
        .map(|l| {
            format!(
                "{} ms{}",
                l.after.as_millis(),
                if l.in_time.contains(&child_id) {
                    ", seen in time"
                } else {
                    ""
                }
            )
        })
        .collect();
    check(
        "no look inside the click's 3 s found the child: the one that took it came after them, and knew it had shown in time",
        with_child
            .first()
            .is_some_and(|l| l.in_time.contains(&child_id))
            && with_child.iter().all(|l| l.after > ACTION_WINDOW),
        format!(
            "looks that found window {child_id}: {told:?}, in {}",
            app_log().display()
        ),
    );
    // The action began by `answered`, so its old reading was due by
    // `answered` + 2.9 s and its 3 s ended by `answered` + 3 s.
    let stall = late
        .turns
        .iter()
        .filter(|(sent, _)| *sent < OLD_READING)
        .max_by_key(|(_, answered)| *answered);
    check(
        "the main thread was busy from before 2.9 s after the click until after its 3 s, so one reading made from it then would have come too late",
        stall.is_some_and(|(_, answered)| *answered > late.answered + ACTION_WINDOW),
        format!(
            "{}; the click was answered in {} ms; {} requests",
            stall.map_or_else(
                || "no request sent before 2.9 s".to_string(),
                |(sent, answered)| {
                    format!(
                        "a request sent {} ms after the click was answered at {} ms",
                        sent.as_millis(),
                        answered.as_millis()
                    )
                }
            ),
            late.answered.as_millis(),
            late.turns.len()
        ),
    );
}

fn child_shown(
    control: &Control,
    id: u64,
    pid: u64,
    front: &str,
    settled: &Value,
    change: &Change,
    late: &Late,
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
    late_for_the_3_s(id, child_id, late);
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
