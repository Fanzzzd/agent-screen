//! With no screen of the user's on, as with the lid closed, real input has
//! nowhere to show its Red Glow, so the Autonomy Mode never lends the
//! pointer. `debugAutonomy noUserScreen` stands in for the closed lid, and
//! `debugActivity` plays hands at rest:
//!
//! - A `real_input` click answers `input_pending` within seconds, names
//!   `noUserScreen`, and was never allowed: no grant opened for it.
//! - `input_queue wait` answers the same way.
//! - With a screen back, the click that no call waits on stays unsent, and
//!   so does the withdrawn one.
//! - A later right click in another app gets the same answer.
//! - So does a click whose screen goes off while the app reads the hands
//!   (`debugAutonomy lidCloses`): the check before the grant finds it.
//! - With a screen the glow doesn't cover yet (`debugAutonomy
//!   glowUnproven`), a click waits on `glowUnavailable`: no grant opens, and
//!   the user's input is never locked.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e noscreen
//!
//! Makes 1 display. Sends no input. Writes only the e2e instance's Autonomy
//! Mode, and puts it back.

use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use agent_screen_tests::{
    Control, Value, check, control::Reply, e2e_only_main, hidclick_app, json, menu_choice_app,
    put_back_autonomy, run, set_autonomy_file, sleep_ms, start_test_app, stop_test_app, watch_glow,
};
use anyhow::{Context, Result, ensure};

const KEY: &str = "noscreen";

fn main() -> ExitCode {
    e2e_only_main(|| {
        run(|| {
            stop_test_app();
            let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
            let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| {
                let control = Control::connect()?;
                let made = control.call(
                    "createDisplay",
                    json!({ "sessionKey": KEY, "title": "No screen", "width": 1280, "height": 800 }),
                )?;
                let id = made["displayId"].clone();
                let mut pids = Vec::new();
                let result = test(&control, &id, &mut pids);
                for (method, params) in [
                    (
                        "inputQueue",
                        json!({ "sessionKey": KEY, "displayId": id, "action": "done" }),
                    ),
                    ("debugShow", json!({ "surface": "autonomy-ask" })),
                    ("debugAutonomy", json!({ "noUserScreen": false })),
                    ("debugActivity", json!({ "clear": true })),
                ] {
                    control.call(method, params).ok();
                }
                for pid in pids {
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
            stop_test_app();
            put_back_autonomy(before);
            result
        })
    })
}

/// What the click waited on, each time that changed, until `stop` is set.
fn waits_until(stop: &AtomicBool, status: &(dyn Fn() -> Result<Value> + Sync)) -> Vec<String> {
    let mut waits: Vec<String> = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        if let Ok(queue) = status()
            && let Some(on) = queue["requests"][0]["waitingOn"].as_str()
            && waits.last().map(String::as_str) != Some(on)
        {
            waits.push(on.to_string());
        }
        sleep_ms(100);
    }
    waits
}

/// A fixture app's window on the display.
struct Fixture<'a> {
    control: &'a Control,
    display: &'a Value,
    window: Value,
}

impl<'a> Fixture<'a> {
    fn launch(
        control: &'a Control,
        display: &'a Value,
        app: &Path,
        pids: &mut Vec<i64>,
    ) -> Result<Self> {
        let launched = control.call(
            "launchApp",
            json!({
                "sessionKey": KEY, "displayId": display, "app": app.to_str(),
                "environment": {
                    "HIDCLICK_DISPLAY": display.to_string(),
                    "MENU_DISPLAY_ID": display.to_string(),
                },
            }),
        )?;
        pids.push(launched["pid"].as_i64().context("its pid")?);
        Ok(Self {
            control,
            display,
            window: launched["window"]["windowId"].clone(),
        })
    }

    fn now(&self) -> Result<Value> {
        let list = self.control.call(
            "listWindows",
            json!({ "sessionKey": KEY, "displayId": self.display }),
        )?;
        list["windows"]
            .as_array()
            .and_then(|w| w.iter().find(|w| w["windowId"] == self.window))
            .cloned()
            .context("the fixture's window left the display")
    }

    /// A `realInput` click with `button` on the middle of the window below
    /// its title bar.
    fn click(&self, button: &str) -> Result<Reply> {
        let frame = self.now()?;
        let side = |key: &str| frame[key].as_i64().context("the window's frame");
        self.control.send(
            "click",
            json!({ "sessionKey": KEY, "displayId": self.display,
                    "x": side("x")? + side("width")? / 2,
                    "y": side("y")? + 28 + (side("height")? - 28) / 2,
                    "button": button, "count": 1, "realInput": true }),
        )
    }
}

fn test(control: &Control, id: &Value, pids: &mut Vec<i64>) -> Result<()> {
    let queue = |action: &str, request: &Value| {
        control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": id, "action": action, "requestId": request }),
        )
    };
    let button = Fixture::launch(control, id, &hidclick_app()?, pids)?;
    let unclicked = || -> Result<bool> {
        Ok(button.now()?["title"]
            .as_str()
            .is_some_and(|t| t.contains("real=0") && t.contains("clicks=0")))
    };

    control.call("debugAutonomy", json!({ "noUserScreen": true }))?;
    // Nothing else may hold the grant back, such as a crash dialog in front.
    control.call(
        "debugActivity",
        json!({ "idleMs": 9000, "buttonDown": false, "keyDown": false, "composing": false,
                "secureInput": false, "systemPrompt": false, "locked": false }),
    )?;
    control.call("debugShow", json!({ "surface": "autonomy-auto" }))?;
    sleep_ms(500);
    let mode = control.call("debugAutonomy", json!({}))?["mode"].clone();
    ensure!(mode == "auto", "setup: the mode is {mode}");

    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let (reply, waits, (glow, opened)) = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| watch_glow(&stop));
        let waits = scope.spawn(|| waits_until(&stop, &|| queue("status", &Value::Null)));
        let reply = button.click("left");
        stop.store(true, Ordering::Relaxed);
        (
            reply,
            waits.join().unwrap_or_default(),
            watcher.join().unwrap_or_default(),
        )
    });
    let took = started.elapsed().as_secs_f64();
    let error = reply?.error.context("the click ran with no user screen")?;
    let status = queue("status", &Value::Null)?;
    let request = status["requests"][0].clone();
    check(
        "with no user screen, a real_input click says so within seconds",
        error.code == "input_pending" && error.message.contains("noUserScreen") && took < 10.0,
        format!("{took:.1} s: {}", error.message),
    );
    check(
        "it was never allowed, and no grant opened for it",
        request["timing"]["allowedAt"].is_null() && opened.is_empty(),
        format!("waited on {waits:?}, glow {glow:?}, opened {opened:?}, {request}"),
    );

    let id_of = request["requestId"].clone();
    let started = Instant::now();
    let waited = queue("wait", &id_of)?["requests"][0].clone();
    let took = started.elapsed().as_secs_f64();
    check(
        "a new wait on it answers the same way",
        waited["lastWaitingOn"] == "noUserScreen" && took < 10.0,
        format!("{took:.1} s: {waited}"),
    );

    control.call("debugAutonomy", json!({ "noUserScreen": false }))?;
    sleep_ms(2500);
    let after = queue("status", &id_of)?["requests"][0].clone();
    check(
        "with a screen back, a click no call waits on stays unsent",
        after["state"] == "queued" && after["timing"]["startedAt"].is_null() && unclicked()?,
        after.to_string(),
    );
    let withdrawn = queue("withdraw", &id_of)?["requests"][0].clone();
    sleep_ms(1500);
    check(
        "withdrawn, it is over and nothing was sent",
        withdrawn["state"] == "stopped" && withdrawn["sent"] == false && unclicked()?,
        withdrawn.to_string(),
    );

    // The next real click, a right one in another app, meets the same
    // answer and nothing left of the first.
    control.call("debugAutonomy", json!({ "noUserScreen": true }))?;
    let other = Fixture::launch(control, id, &menu_choice_app()?, pids)?;
    let started = Instant::now();
    let error = other
        .click("right")?
        .error
        .context("the right click ran with no user screen")?;
    let took = started.elapsed().as_secs_f64();
    check(
        "a later right click in another app says so within seconds too",
        error.code == "input_pending" && error.message.contains("noUserScreen") && took < 10.0,
        format!("{took:.1} s: {}", error.message),
    );
    queue(
        "withdraw",
        &queue("status", &Value::Null)?["requests"][0]["requestId"],
    )?;

    // The lid closes between the check that starts a look at the hands and
    // the grant that look leads to.
    control.call(
        "debugAutonomy",
        json!({ "noUserScreen": false, "lidCloses": true }),
    )?;
    let error = button
        .click("left")?
        .error
        .context("the click ran as the screen went off")?;
    let status = queue("status", &Value::Null)?;
    let request = status["requests"]
        .as_array()
        .and_then(|all| all.iter().find(|r| r["state"] == "queued"))
        .cloned()
        .context("the click's request")?;
    check(
        "a screen that goes off during the look at the hands opens no grant either",
        error.message.contains("noUserScreen")
            && request["timing"]["allowedAt"].is_null()
            && request["timing"]["startedAt"].is_null()
            && unclicked()?,
        format!("{}: {request}", error.message),
    );
    queue("withdraw", &request["requestId"])?;
    unproven(control, &button, &queue)?;
    check(
        "nor was it sent",
        unclicked()?,
        button.now()?["title"].to_string(),
    );
    Ok(())
}

/// A click with a screen the glow may lack.
fn unproven(
    control: &Control,
    button: &Fixture<'_>,
    queue: &dyn Fn(&str, &Value) -> Result<Value>,
) -> Result<()> {
    control.call(
        "debugAutonomy",
        json!({ "noUserScreen": false, "glowUnproven": true }),
    )?;
    let stop = AtomicBool::new(false);
    let (reply, seen, opened) = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| watch_glow(&stop));
        let click = scope.spawn(|| button.click("left"));
        let mut seen = Vec::new();
        for _ in 0..30 {
            sleep_ms(100);
            let now = control.call("debugAutonomy", json!({}))?;
            seen.push((now["waitingOn"].clone(), now["armedHold"]["armed"].clone()));
        }
        let waiting = queue("status", &Value::Null)?["requests"]
            .as_array()
            .and_then(|all| all.iter().find(|r| r["state"] == "queued"))
            .map(|r| r["requestId"].clone());
        queue("withdraw", &waiting.unwrap_or_default())?;
        let reply = click.join().ok();
        stop.store(true, Ordering::Relaxed);
        let (_, opened) = watcher.join().unwrap_or_default();
        anyhow::Ok((reply, seen, opened))
    })?;
    check(
        "a glow that may lack a screen opens no grant and locks no input",
        reply.is_some_and(|r| r.is_ok_and(|r| r.error.is_some()))
            && seen.iter().any(|(on, _)| on == "glowUnavailable")
            && seen.iter().all(|(_, armed)| armed == false)
            && opened.is_empty(),
        format!("opened {opened:?}, {seen:?}"),
    );
    Ok(())
}
