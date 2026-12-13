//! Auto opens the Input Grant itself while the user's hands rest (ADR
//! 0025), with `debugActivity` playing their idle time and the real
//! pointer doing the click:
//!
//! - At rest, a `real_input` click on the `HIDClick` fixture runs with no
//!   card: the Red Glow goes armed, live, off; `openedBy` is `mode`; the
//!   pointer and the stand-in front app (keyholder) are back after.
//! - With the hands busy the request waits, `waitingOn` `userActive`. A
//!   second call's wait that times out leaves the click's own call
//!   waiting; once that one times out too, with the hands still busy, it
//!   says `detached`, never `userActive`, with the hands at rest too, and
//!   no grant opens for it (#342).
//! - With the armed hold failing (`debugAutonomy holdFails`) or the input
//!   observer down (`observerDown`), a request at rest says why
//!   (`armedHoldUnavailable`, `observerUnavailable`) and no grant opens;
//!   once the blocker clears the grant opens by itself and the waiting
//!   click runs, with no new call (#342). The housekeeping tick turns off
//!   (`tickOff`) after the first attempt reports the blocker, so only the
//!   mode's own retry can open it.
//! - A key the user presses during a mode's loan, handed to the armed
//!   hold's handler (`debugAutonomy injectKey`, posted nowhere), ends the
//!   loan (a long drag); the armed hold delivers it to the stand-in's
//!   field, `interrupted` is set, and the next grant waits. The key goes
//!   in only with the stand-in in front at the drag's start, the drag
//!   running under the mode's grant, the hold armed and the stand-in saved
//!   as the front app to put back; otherwise the check is skipped, and
//!   says so.
//! - A Protected App's target opens the card in Auto.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e autoinput
//!
//! Makes 1 display. Moves your pointer and puts a small window in front on
//! your screen for about three minutes: keep your hands off the Mac. Writes only
//! the e2e instance's `autonomy-e2e.json`, and puts it back.
//! With an input method current, as Pinyin, it selects a plain keyboard
//! layout while it runs, so its keys aren't composed, and puts your input
//! source back.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use agent_screen_tests::{
    Control, Holder, Value, allow_on_your_screen, at_rest, check, e2e_only_main, e2e_println, hid,
    hidclick_app, json, locked, probe, put_back_autonomy, run, set_autonomy_file, skip, sleep_ms,
    start_test_app, stop_test_app, tool_app_as, wait_glow, watch_glow,
};
use anyhow::{Context, Result, ensure};

const KEY: &str = "autoinput";
const GUARD_BUNDLE: &str = "app.agentscreen.e2e.autoguardclick";

fn main() -> ExitCode {
    e2e_only_main(|| {
        if locked() {
            skip("the screen is locked, and this test moves the real pointer");
        }
        run(|| {
            allow_on_your_screen(
                "keyholder",
                240_000,
                "the stand-in for your front app, on your screen on purpose",
            );
            stop_test_app();
            let before = set_autonomy_file(&json!({ "mode": "ask", "protected": [GUARD_BUNDLE] }))?;
            let pointer = hid(&["where"])?;
            let front = probe(&["frontpid"])?;
            // The keys it posts are typed as keys, not into an input method.
            let source = agent_screen_tests::plain_keyboard();
            let mut pids = Vec::new();
            let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| {
                let control = Control::connect()?;
                let made = control.call(
                "createDisplay",
                json!({ "sessionKey": KEY, "title": "Auto input", "width": 1280, "height": 800 }),
            )?;
                let id = made["displayId"].clone();
                let result = test(&control, &id, &mut pids);
                control.call("debugActivity", json!({ "clear": true })).ok();
                control
                    .call(
                        "debugAutonomy",
                        json!({ "holdFails": false, "observerDown": false, "tickOff": false }),
                    )
                    .ok();
                control
                    .call("debugShow", json!({ "surface": "autonomy-ask" }))
                    .ok();
                control
                    .call(
                        "inputQueue",
                        json!({ "sessionKey": KEY, "displayId": id, "action": "done" }),
                    )
                    .ok();
                for pid in &pids {
                    std::process::Command::new("/bin/kill")
                        .arg(pid.to_string())
                        .status()
                        .ok();
                }
                control
                    .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
                    .ok();
                result
            });
            let at: Vec<&str> = pointer.split_whitespace().collect();
            if let [x, y] = at[..] {
                hid(&["warp", x, y]).ok();
            }
            if probe(&["frontpid"]).unwrap_or_default() != front {
                probe(&["activate", front.trim()]).ok();
            }
            agent_screen_tests::restore_input_source(source);
            stop_test_app();
            put_back_autonomy(before);
            result
        })
    })
}

/// A count the fixture writes into its title, as `real=1`.
fn seen(title: &str, key: &str) -> i64 {
    title
        .split_whitespace()
        .find_map(|part| part.strip_prefix(&format!("{key}=")))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Launch a `HIDClick` app on the display: its window and the middle of its
/// button.
fn launch(
    control: &Control,
    id: &Value,
    app: &std::path::Path,
    pids: &mut Vec<i64>,
) -> Result<(Value, (i64, i64))> {
    let launched = control.call(
        "launchApp",
        json!({
            "sessionKey": KEY, "displayId": id, "app": app.to_str(),
            "environment": { "HIDCLICK_DISPLAY": id.to_string() },
        }),
    )?;
    pids.push(launched["pid"].as_i64().context("its pid")?);
    let window = launched["window"]["windowId"].clone();
    let w = frame(control, id, &window)?;
    let (wx, wy, ww, wh) = (
        w["x"].as_i64().context("x")?,
        w["y"].as_i64().context("y")?,
        w["width"].as_i64().context("width")?,
        w["height"].as_i64().context("height")?,
    );
    // The button fills the window below its title bar.
    Ok((window, (wx + ww / 2, wy + 28 + (wh - 28) / 2)))
}

fn frame(control: &Control, id: &Value, window: &Value) -> Result<Value> {
    let list = control.call("listWindows", json!({ "sessionKey": KEY, "displayId": id }))?;
    list["windows"]
        .as_array()
        .and_then(|w| w.iter().find(|w| w["windowId"] == *window))
        .cloned()
        .context("the fixture's window left the display")
}

/// The queued request in an `inputQueue status` reply.
fn queued(queue: &Value) -> Value {
    queue["requests"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["state"] == "queued"))
        .cloned()
        .unwrap_or_default()
}

/// The request with this id in an `inputQueue status` reply.
fn by_id(queue: &Value, request: &Value) -> Value {
    queue["requests"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["requestId"] == *request))
        .cloned()
        .unwrap_or_default()
}

/// Whether a process still runs.
fn alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn where_now() -> (f64, f64) {
    let at = hid(&["where"]).unwrap_or_default();
    let mut parts = at.split_whitespace().filter_map(|p| p.parse().ok());
    (parts.next().unwrap_or(0.0), parts.next().unwrap_or(0.0))
}

#[expect(clippy::too_many_lines, reason = "one linear scenario")]
fn test(control: &Control, id: &Value, pids: &mut Vec<i64>) -> Result<()> {
    let status = || {
        control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": id, "action": "status" }),
        )
    };
    let activity = |v: Value| control.call("debugActivity", v);
    let withdraw = |request: &Value| {
        control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": id, "action": "withdraw", "requestId": request }),
        )
    };
    let (window, middle) = launch(control, id, &hidclick_app()?, pids)?;
    let title = || -> Result<String> {
        Ok(frame(control, id, &window)?["title"]
            .as_str()
            .unwrap_or_default()
            .to_string())
    };

    agent_screen_tests::countdown();
    let holder = Holder::start(240)?;
    sleep_ms(1500);
    holder.activate();
    sleep_ms(500);
    ensure!(
        probe(&["frontpid"])?.trim() == holder.pid().to_string(),
        "setup: the stand-in isn't in front"
    );
    let pointer = where_now();

    // At rest: the mode opens the grant, with no card.
    activity(json!({ "idleMs": 9000 }))?;
    control.call("debugShow", json!({ "surface": "autonomy-auto" }))?;
    sleep_ms(800);
    ensure!(at_rest(control), "setup: the hands don't read At Rest");
    let stop = AtomicBool::new(false);
    let (reply, (glow, opened)) = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| watch_glow(&stop));
        let reply = control.call(
            "click",
            json!({ "sessionKey": KEY, "displayId": id, "x": middle.0, "y": middle.1,
                    "button": "left", "count": 1, "realInput": true }),
        );
        sleep_ms(800);
        stop.store(true, Ordering::Relaxed);
        (reply, watcher.join().unwrap_or_default())
    });
    let now = title()?;
    check(
        "at rest, a real_input click runs with no card and the user's pointer",
        reply.as_ref().is_ok_and(|r| r["route"] == "real_input") && seen(&now, "real") == 1,
        format!("{now:?} {reply:?}"),
    );
    let armed = glow.iter().position(|s| s == "armed");
    let live = glow.iter().position(|s| s == "live");
    check(
        "the Red Glow goes armed, live, then off",
        armed.is_some()
            && live.is_some()
            && armed < live
            && glow.last().is_some_and(|s| s == "off"),
        format!("{glow:?}"),
    );
    check(
        "the grant says the mode opened it",
        opened.iter().any(|o| o == "auto"),
        format!("{opened:?}"),
    );
    let queue = status()?;
    let back = where_now();
    let front = probe(&["frontpid"])?;
    check(
        "the grant ended by itself, and the pointer and the stand-in front app are back",
        queue["grantActive"] == false
            && front.trim() == holder.pid().to_string()
            && (back.0 - pointer.0).abs() < 1.5
            && (back.1 - pointer.1).abs() < 1.5,
        format!("{queue} front {front:?} pointer {pointer:?} -> {back:?}"),
    );

    // The hands busy: the request waits for them.
    activity(json!({ "idleMs": 1000 }))?;
    let call = control.begin(
        "click",
        json!({ "sessionKey": KEY, "displayId": id, "x": middle.0, "y": middle.1,
                "button": "left", "count": 1, "realInput": true }),
    )?;
    sleep_ms(1200);
    let queue = status()?;
    let request = queued(&queue);
    check(
        "with the hands busy the request waits for them, with no grant",
        request["waitingOn"] == "userActive" && queue["grantActive"] == false,
        queue.to_string(),
    );
    // A second call's wait that gives up leaves the click's own call
    // waiting on it.
    control.call(
        "inputQueue",
        json!({ "sessionKey": KEY, "displayId": id, "action": "wait",
                "requestId": request["requestId"], "timeout": 0.3 }),
    )?;
    let queue = status()?;
    check(
        "a second call's timed-out wait leaves the click's call waiting",
        by_id(&queue, &request["requestId"])["waitingOn"] == "userActive",
        queue.to_string(),
    );
    // The click's call gives up too, its 60 s over, with the hands still
    // busy: nothing drives the request, and with the hands at rest it
    // still never says userActive and never runs (#342).
    let reply = call.wait();
    let queue = status()?;
    let detached = by_id(&queue, &request["requestId"]);
    check(
        "its last call timed out, the request says detached and sent nothing",
        reply
            .as_ref()
            .is_err_and(|e| e.to_string().contains("input_pending"))
            && detached["waitingOn"] == "detached"
            && seen(&title()?, "real") == 1,
        format!("{queue} {reply:?}"),
    );
    activity(json!({ "idleMs": 9000 }))?;
    sleep_ms(1500);
    let queue = status()?;
    check(
        "detached, with the hands at rest, it still says detached, no grant opens and no click runs",
        by_id(&queue, &request["requestId"])["waitingOn"] == "detached"
            && queue["grantActive"] == false
            && seen(&title()?, "real") == 1,
        queue.to_string(),
    );
    withdraw(&request["requestId"])?;

    // What keeps the mode from opening a grant is named, and once it
    // clears the grant opens by itself: the waiting click runs (#342).
    let mut real = 1;
    for (switch, reason) in [
        ("holdFails", "armedHoldUnavailable"),
        ("observerDown", "observerUnavailable"),
    ] {
        sleep_ms(1500);
        control.call("debugAutonomy", json!({ switch: true, "tickOff": false }))?;
        let call = control.begin(
            "click",
            json!({ "sessionKey": KEY, "displayId": id, "x": middle.0, "y": middle.1,
                    "button": "left", "count": 1, "realInput": true }),
        )?;
        sleep_ms(1500);
        let queue = status()?;
        check(
            &format!("with {switch}, the request at rest says {reason} and no grant opens"),
            queued(&queue)["waitingOn"] == reason
                && queue["grantActive"] == false
                && seen(&title()?, "real") == real,
            queue.to_string(),
        );
        // The first attempt reported the blocker. With the tick off, only
        // the mode's own retry can open the grant once it clears.
        control.call("debugAutonomy", json!({ "tickOff": true }))?;
        control.call("debugAutonomy", json!({ switch: false }))?;
        let reply = call.wait();
        control.call("debugAutonomy", json!({ "tickOff": false }))?;
        real += 1;
        // The fixture's title, read through the window list, may lag its
        // click by a moment.
        let mut now = title()?;
        for _ in 0..20 {
            if seen(&now, "real") >= real {
                break;
            }
            sleep_ms(100);
            now = title()?;
        }
        let ran =
            reply.as_ref().is_ok_and(|r| r["route"] == "real_input") && seen(&now, "real") == real;
        check(
            &format!("{switch} cleared, the grant opens by itself and the click runs"),
            ran,
            format!("{now:?} (expected real={real}) {reply:?}"),
        );
        if !ran {
            anyhow::bail!("{switch}: the waiting click didn't recover, stopping here");
        }
    }

    // The user's key during a mode's loan: a long drag, and a key as it
    // goes out.
    activity(json!({ "idleMs": 9000 }))?;
    sleep_ms(400);
    // The key is untagged and goes to whatever is in front: the stand-in
    // must be, before the drag is asked for.
    if probe(&["frontpid"])?.trim() != holder.pid().to_string() || !alive(holder.pid()) {
        anyhow::bail!("the stand-in isn't in front before the drag; sent no key");
    }
    let typed_before = holder.text();
    // The drag runs under the mode's grant, the hold is armed, and the
    // stand-in is the front app the grant puts back: the running drag's
    // request id, then.
    let loan_ready = || -> Result<Option<Value>> {
        let queue = status()?;
        let state = control.call("debugAutonomy", json!({}))?;
        let drag = queue["requests"].as_array().and_then(|r| {
            r.iter().find(|r| {
                r["state"] == "running"
                    && r["reason"]
                        .as_str()
                        .is_some_and(|w| w.starts_with("Drag from"))
            })
        });
        let ready = queue["openedBy"] == "mode"
            && state["grant"] == "auto"
            && state["armedHold"]["armed"] == true
            && state["savedFront"].as_i64() == Some(i64::from(holder.pid()))
            && alive(holder.pid());
        Ok(drag.filter(|_| ready).map(|r| r["requestId"].clone()))
    };
    // The key goes to the armed hold's own handler, posted nowhere, and
    // only while it holds for that drag: never a global key that could
    // reach whatever is in front once the drag ends.
    let (dragged, injected) = std::thread::scope(|scope| {
        let drag = scope.spawn(|| {
            control.call(
                "drag",
                json!({ "sessionKey": KEY, "displayId": id, "realInput": true,
                        "fromX": middle.0 - 150, "fromY": middle.1,
                        "toX": middle.0 + 150, "toY": middle.1 }),
            )
        });
        let request = if wait_glow(control, "live", 8000) {
            loan_ready().ok().flatten()
        } else {
            None
        };
        let injected = match request {
            Some(request) => control
                .call(
                    "debugAutonomy",
                    json!({ "injectKey": 0, "requestId": request }),
                )
                .map(|r| r["injected"].clone())
                .unwrap_or_else(|e| json!({ "kept": false, "refused": e.to_string() })),
            None => {
                json!({ "kept": false, "refused": "the drag wasn't running under the mode's grant with the hold armed and the stand-in saved" })
            }
        };
        (drag.join().expect("drag thread"), injected)
    });
    if injected["kept"] != true {
        // Without the hold's own handler there is no safe way to press a
        // key: these checks don't run, and no key went out.
        e2e_println!(
            "skip: the user's key during a mode's loan: {}; sent no key",
            injected["refused"]
        );
        dragged.ok();
    } else {
        sleep_ms(1500);
        let queue = status()?;
        let state = control.call("debugAutonomy", json!({}))?;
        check(
            "the drag ran in a loan the mode opened, and the user's key stopped it",
            dragged.is_err(),
            format!("{dragged:?}"),
        );
        check(
            "the key ends the grant and marks the interruption",
            queue["grantActive"] == false && state["tracker"]["hands"]["interrupted"] == true,
            format!("{queue} {}", state["tracker"]["hands"]),
        );
        check(
            "the armed hold delivers the key to the stand-in's field, which is in front again",
            holder.text() == format!("{typed_before}a")
                && probe(&["frontpid"])?.trim() == holder.pid().to_string(),
            format!("{:?} -> {:?}", typed_before, holder.text()),
        );
        let call = control.begin(
            "click",
            json!({ "sessionKey": KEY, "displayId": id, "x": middle.0, "y": middle.1,
                    "button": "left", "count": 1, "realInput": true }),
        )?;
        sleep_ms(1200);
        let queue = status()?;
        let waiting = queued(&queue);
        check(
            "after an interruption the next grant waits for a longer rest",
            waiting["waitingOn"] == "userActive" && queue["grantActive"] == false,
            queue.to_string(),
        );
        if !waiting["requestId"].is_null() {
            withdraw(&waiting["requestId"])?;
        }
        call.wait().ok();
    }

    // A Protected App's target asks, in Auto too.
    let guard = tool_app_as("hidclick", "AutoGuardClick", "autoguardclick")?;
    let (_, at) = launch(control, id, &guard, pids)?;
    let call = control.begin(
        "click",
        json!({ "sessionKey": KEY, "displayId": id, "x": at.0, "y": at.1,
                "button": "left", "count": 1, "realInput": true }),
    )?;
    sleep_ms(1200);
    let queue = status()?;
    let icon = control.call("debugIcon", json!({}))?;
    let asking = queue["requests"]
        .as_array()
        .is_some_and(|r| r.iter().any(|r| r["waitingOn"] == "approval"));
    check(
        "a Protected App's target opens the card in Auto",
        asking && queue["grantActive"] == false && icon["askingCount"].as_u64() >= Some(1),
        format!("{queue} {icon}"),
    );
    control.call(
        "debugShow",
        json!({ "sessionKey": KEY, "surface": "input-queue-decline", "displayId": id }),
    )?;
    let reply = call.wait();
    check(
        "declined, it answers input_pending",
        reply
            .as_ref()
            .is_err_and(|e| e.to_string().contains("input_pending")),
        format!("{reply:?}"),
    );
    drop(holder);
    Ok(())
}
