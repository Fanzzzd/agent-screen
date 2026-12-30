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
//! - A click whose screen goes off while the app reads the hands
//!   (`debugAutonomy lidCloses`) gets the same answer: the check before the
//!   grant finds it.
//! - With a screen the glow doesn't cover yet (`debugAutonomy
//!   glowUnproven`), a click waits on `glowUnavailable`: no grant opens, and
//!   the user's input is never locked.
//! - A later right click in another app is told `noUserScreen` as well.
//!
//! Each click is checked by its own request, which names the app it hit,
//! and by that app's own count of presses.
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
    Control, Value, beside, check, control::Reply, e2e_only_main, hidclick_app, json,
    menu_choice_app, never_ran, new_request, put_back_autonomy, request_ids, run,
    set_autonomy_file, sleep_ms, start_test_app, stop_test_app, watch_glow,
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
                    (
                        "debugAutonomy",
                        json!({ "noUserScreen": false, "glowUnproven": false }),
                    ),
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
    app: String,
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
            app: app
                .file_stem()
                .context("the app's name")?
                .to_string_lossy()
                .into_owned(),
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
    /// its title bar, refused when another window is there.
    fn click(&self, button: &str) -> Result<Reply> {
        let frame = self.now()?;
        let side = |key: &str| frame[key].as_i64().context("the window's frame");
        self.control.send(
            "click",
            json!({ "sessionKey": KEY, "displayId": self.display,
                    "x": side("x")? + side("width")? / 2,
                    "y": side("y")? + 28 + (side("height")? - 28) / 2,
                    "button": button, "count": 1, "realInput": true,
                    "ownWindows": [self.window] }),
        )
    }

    fn queue(&self, action: &str, request: &Value) -> Result<Value> {
        self.control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": self.display, "action": action,
                    "requestId": request }),
        )
    }

    /// The request a click made since the queue listed `known`. Its reason
    /// names the app that the click hit.
    fn asked(&self, known: &[u64]) -> Result<Value> {
        let request = new_request(&self.queue("status", &Value::Null)?, known)?;
        let hit = format!(" in {} ", self.app);
        ensure!(
            request["reason"].as_str().is_some_and(|r| r.contains(&hit)),
            "setup: the click hit another window than {}'s: {request}",
            self.app
        );
        Ok(request)
    }

    fn known(&self) -> Result<Vec<u64>> {
        Ok(request_ids(&self.queue("status", &Value::Null)?))
    }

    /// Its entry as `asked` is withdrawn.
    fn withdraw(&self, asked: &Value) -> Result<Value> {
        new_request(&self.queue("withdraw", &asked["requestId"])?, &[])
    }

    /// Click with `button`, which must find no screen for the glow, and
    /// withdraw that click.
    fn finds_no_screen(&self, button: &str, name: &str) -> Result<()> {
        let known = self.known()?;
        let started = Instant::now();
        let error = self
            .click(button)?
            .error
            .with_context(|| format!("{name}: the click ran"))?;
        let took = started.elapsed().as_secs_f64();
        let asked = self.asked(&known)?;
        let withdrawn = self.withdraw(&asked)?;
        check(
            name,
            error.code == "input_pending"
                && error.message.contains("noUserScreen")
                && took < 10.0
                && never_ran("noUserScreen", &asked, &withdrawn),
            format!("{took:.1} s: {}; {asked} -> {withdrawn}", error.message),
        );
        Ok(())
    }
}

fn test(control: &Control, id: &Value, pids: &mut Vec<i64>) -> Result<()> {
    let button = Fixture::launch(control, id, &hidclick_app()?, pids)?;
    let unclicked = || -> Result<bool> {
        Ok(button.now()?["title"]
            .as_str()
            .is_some_and(|t| t.contains("down=0 real=0 clicks=0")))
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

    let started = Instant::now();
    let ((reply, waits), seen) = beside(watch_glow, || {
        beside(
            |stop| waits_until(stop, &|| button.queue("status", &Value::Null)),
            || button.click("left"),
        )
    });
    let took = started.elapsed().as_secs_f64();
    let (glow, opened) = seen?;
    let error = reply?.error.context("the click ran with no user screen")?;
    let request = button.asked(&[])?;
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

    let id_of = &request["requestId"];
    let started = Instant::now();
    let waited = new_request(&button.queue("wait", id_of)?, &[])?;
    let took = started.elapsed().as_secs_f64();
    check(
        "a new wait on it answers the same way",
        waited["requestId"] == *id_of && waited["lastWaitingOn"] == "noUserScreen" && took < 10.0,
        format!("{took:.1} s: {waited}"),
    );

    control.call("debugAutonomy", json!({ "noUserScreen": false }))?;
    sleep_ms(2500);
    let after = new_request(&button.queue("status", id_of)?, &[])?;
    check(
        "with a screen back, a click no call waits on stays unsent",
        after["requestId"] == *id_of
            && after["state"] == "queued"
            && after["timing"]["startedAt"].is_null()
            && unclicked()?,
        after.to_string(),
    );
    let withdrawn = button.withdraw(&request)?;
    sleep_ms(1500);
    check(
        "withdrawn, it is over and nothing was sent",
        never_ran("noUserScreen", &after, &withdrawn) && unclicked()?,
        withdrawn.to_string(),
    );

    // The lid closes between the check that starts a look at the hands and
    // the one that would open the grant.
    control.call("debugAutonomy", json!({ "lidCloses": true }))?;
    button.finds_no_screen(
        "left",
        "a screen that goes off during the look at the hands opens no grant either",
    )?;
    control.call(
        "debugAutonomy",
        json!({ "noUserScreen": false, "glowUnproven": true }),
    )?;
    unproven(&button)?;
    sleep_ms(1000);
    check(
        "none of those clicks reached the window they hit",
        unclicked()?,
        button.now()?["title"].to_string(),
    );

    // Last, as its window covers the other one: the next real click, a
    // right one in another app, meets the same answer and nothing left of
    // the ones before.
    control.call(
        "debugAutonomy",
        json!({ "noUserScreen": true, "glowUnproven": false }),
    )?;
    Fixture::launch(control, id, &menu_choice_app()?, pids)?.finds_no_screen(
        "right",
        "a later right click in another app says so within seconds too",
    )
}

/// A click with a screen the glow may lack waits until it is withdrawn.
fn unproven(button: &Fixture<'_>) -> Result<()> {
    let known = button.known()?;
    let ((reply, ended), seen) = beside(watch_glow, || {
        // Its end lets the click's call return, and the call has its own.
        beside(
            |_| wait_and_withdraw(button, &known),
            || button.click("left"),
        )
    });
    let (_, opened) = seen?;
    let (armed, asked, withdrawn) = ended?;
    let error = reply?.error;
    check(
        "a glow that may lack a screen opens no grant and locks no input",
        error.is_some()
            && !armed
            && opened.is_empty()
            && never_ran("glowUnavailable", &asked, &withdrawn),
        format!("armed {armed}, opened {opened:?}, {error:?}; {asked} -> {withdrawn}"),
    );
    Ok(())
}

/// Whether the user's input was locked in the 3 s after a click, whose
/// request is then withdrawn, and that request before and after.
fn wait_and_withdraw(button: &Fixture<'_>, known: &[u64]) -> Result<(bool, Value, Value)> {
    let mut armed = false;
    for _ in 0..100 {
        sleep_ms(30);
        let now = button.control.call("debugAutonomy", json!({}))?;
        armed |= now["armedHold"]["armed"]
            .as_bool()
            .context("whether the hold is armed")?;
    }
    let asked = button.asked(known)?;
    let withdrawn = button.withdraw(&asked)?;
    Ok((armed, asked, withdrawn))
}
