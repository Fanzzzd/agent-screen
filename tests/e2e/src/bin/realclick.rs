//! A click with your real pointer, after a background click had no effect
//! (ADR 0013, "Clicks"; issue #134). The fixture, tools/hidclick.swift, is
//! one big button that takes a click only while the HID system reads the
//! mouse button down, as some apps check. A click sent in the background
//! reaches it but stays red. The same click with realInput asks for your
//! pointer on the approval card, which names the click and the app;
//! allowed, as the card's Allow does, the window comes forward, your
//! pointer clicks the button, it turns green, and the call reports route
//! `real_input`. The approval then ends at once and your pointer and front
//! app come back. A double click allowed the same way arrives as one
//! double click. A click made while an approval from `input_queue`'s
//! request lasts runs at once, three times. A right click with
//! realInput is refused at once, as the menu it opened would close when
//! the user's app came back. A click
//! declined reports `input_pending` and sends nothing, not even the
//! background click. A click whose target changes while the user decides,
//! the fixture turning white, clicks nothing once allowed and tells the
//! agent to take a new screenshot.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e realclick
//!
//! Makes 1 display. Moves your pointer for a second, five times: keep your hands
//! off the mouse and keyboard while the sign says so.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, check, click_card_button, debug_pid, e2e_eprintln, hid, hidclick_app, instance,
    json, locked, probe, run, skip, sleep_ms, start_test_app,
};
use anyhow::{Context, Result};

const KEY: &str = "realclick";

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Point {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CGEventGetLocation(event: *mut std::ffi::c_void) -> Point;
    fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *mut std::ffi::c_void);
}

fn cursor() -> Point {
    // SAFETY: the event comes from `CGEventCreate` and is read and released
    // exactly once, before it can be used again; a null source asks for the
    // combined session state.
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        let at = CGEventGetLocation(event);
        CFRelease(event);
        at
    }
}

fn main() -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    if locked() {
        skip("the screen is locked, and this test moves the real pointer");
    }
    run(|| {
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let control = Control::connect()?;
        let made = control.call(
            "createDisplay",
            json!({ "sessionKey": KEY, "title": "Real click", "width": 1280, "height": 800 }),
        )?;
        let id = made["displayId"].clone();
        let mut pid = None;
        let pointer = cursor();
        let front = probe(&["frontpid"])?;
        let result = test(&control, &id, &mut pid);
        if let Some(pid) = pid {
            std::process::Command::new("/bin/kill")
                .arg(pid.to_string())
                .status()
                .ok();
        }
        control
            .call(
                "inputQueue",
                json!({ "sessionKey": KEY, "displayId": id, "action": "done" }),
            )
            .ok();
        control
            .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
            .ok();
        hid(&["warp", &pointer.x.to_string(), &pointer.y.to_string()]).ok();
        if probe(&["frontpid"])? != front {
            probe(&["activate", front.trim()])?;
        }
        result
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

/// What the steps share: the control socket, the display, the fixture's
/// window and the middle of its button.
struct Fixture<'a> {
    control: &'a Control,
    id: &'a Value,
    window: Value,
    middle: (i64, i64),
}

/// Where the user's front app and pointer were before a real click, which
/// `Fixture::put_back` checks they return to.
struct Home {
    front: String,
    pointer: Point,
}

impl Fixture<'_> {
    fn frame(&self) -> Result<Value> {
        let list = self.control.call(
            "listWindows",
            json!({ "sessionKey": KEY, "displayId": self.id }),
        )?;
        list["windows"]
            .as_array()
            .and_then(|w| w.iter().find(|w| w["windowId"] == self.window))
            .cloned()
            .context("the fixture's window left the display")
    }

    fn title(&self) -> Result<String> {
        Ok(self.frame()?["title"]
            .as_str()
            .unwrap_or_default()
            .to_string())
    }

    fn status(&self) -> Result<Value> {
        self.control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": self.id, "action": "status" }),
        )
    }

    /// Shows one of the approval card's surfaces, as the user's click would.
    fn show(&self, surface: &str) -> Result<()> {
        self.control.call(
            "debugShow",
            json!({ "sessionKey": KEY, "surface": surface, "displayId": self.id }),
        )?;
        Ok(())
    }

    /// A click the user answers from the card while the call waits.
    fn answered(
        &self,
        surface: &str,
        at: (i64, i64),
        button: &str,
        count: i64,
    ) -> Result<(Value, Result<Value>)> {
        let call = self.control.begin(
            "click",
            json!({ "sessionKey": KEY, "displayId": self.id, "x": at.0, "y": at.1,
                    "button": button, "count": count, "realInput": true }),
        )?;
        sleep_ms(800);
        let asked = self.status()?;
        self.show(surface)?;
        Ok((asked, call.wait()))
    }

    /// The approval ends by itself and the user's front app and pointer come back.
    fn put_back(&self, home: &Home, what: &str) -> Result<()> {
        let mut queue = self.status()?;
        for _ in 0..30 {
            if queue["grantActive"] == false {
                break;
            }
            sleep_ms(100);
            queue = self.status()?;
        }
        sleep_ms(500);
        let front_after = probe(&["frontpid"])?;
        let back = cursor();
        let pointer = home.pointer;
        check(
            &format!(
                "after {what}, the approval has ended by itself, no button is held, and your front app and pointer are back"
            ),
            queue["grantActive"] == false
                // SAFETY: `CGEventSourceButtonState` only reads the session's button state.
                && !(0..3).any(|b| unsafe { CGEventSourceButtonState(1, b) })
                && front_after == home.front
                && (back.x - pointer.x).abs() < 1.5
                && (back.y - pointer.y).abs() < 1.5,
            format!(
                "{queue}, front {:?} -> {front_after:?}, pointer {pointer:?} -> {back:?}",
                home.front
            ),
        );
        Ok(())
    }
}

fn test(control: &Control, id: &Value, pid: &mut Option<i64>) -> Result<()> {
    let app = hidclick_app()?;
    let launched = control.call(
        "launchApp",
        json!({
            "sessionKey": KEY,
            "displayId": id,
            "app": app.to_str(),
            "environment": { "HIDCLICK_DISPLAY": id.to_string() },
        }),
    )?;
    *pid = launched["pid"].as_i64();
    let mut fx = Fixture {
        control,
        id,
        window: launched["window"]["windowId"].clone(),
        middle: (0, 0),
    };
    let w = fx.frame()?;
    let (wx, wy, ww, wh) = (
        w["x"].as_i64().context("x")?,
        w["y"].as_i64().context("y")?,
        w["width"].as_i64().context("width")?,
        w["height"].as_i64().context("height")?,
    );
    // The button fills the window below its title bar.
    fx.middle = (wx + ww / 2, wy + 28 + (wh - 28) / 2);

    let after = background_click_stays_red(&fx)?;
    if std::env::args().any(|arg| arg == "--observer-timeout") {
        observer_timeout_keeps_grant_revoked(&fx)?;
    }
    let home = allowed_click_runs_with_real_pointer(&fx, &after)?;
    if std::env::args().any(|arg| arg == "--allow-only") {
        return Ok(());
    }
    allowed_double_click(&fx, &home)?;
    click_during_approval_starts_at_once(&fx, &home)?;
    refused_clicks(&fx)?;
    declined_click_sends_nothing(&fx)?;
    changed_target_clicks_nothing(&fx, &home, pid.context("the fixture's pid")?)
}

/// Red: the background click reaches the button, but the HID system
/// doesn't read its button down. Returns the fixture's title afterwards.
fn background_click_stays_red(fx: &Fixture) -> Result<String> {
    let middle = fx.middle;
    let posted = fx.control.call(
        "click",
        json!({ "sessionKey": KEY, "displayId": fx.id, "x": middle.0, "y": middle.1 }),
    );
    sleep_ms(500);
    let after = fx.title()?;
    check(
        "a click sent in the background reaches the button, which stays red: the HID button read up",
        posted.as_ref().is_ok_and(|r| r["route"].is_null())
            && seen(&after, "down") >= 1
            && seen(&after, "real") == 0,
        format!("{after:?} {posted:?}"),
    );
    Ok(after)
}

/// Open a grant with no executable action, then disable the real tap
/// through the same handler as `TapDisabledByTimeout`. Recovery must
/// leave this grant revoked; only the fresh Allow later may execute.
fn observer_timeout_keeps_grant_revoked(fx: &Fixture) -> Result<()> {
    let control = fx.control;
    control.call(
        "inputQueue",
        json!({ "sessionKey": KEY, "displayId": fx.id, "action": "request",
            "operation": "observer-timeout-preview", "reason": "Test observer recovery", "timeout": 0 }),
    )?;
    sleep_ms(800);
    click_card_button(control, debug_pid().context("no test app")?, "input-allow")?;
    anyhow::ensure!(
        fx.status()?["grantActive"] == true,
        "preview grant did not open"
    );
    let disabled = control.call("debugInputObserver", json!({ "action": "timeout" }))?;
    check(
        "timeout disables the actual tap and observer",
        disabled["watching"] == false && disabled["enabled"] == false,
        disabled.to_string(),
    );
    sleep_ms(2500);
    let health = control.call("debugInputObserver", json!({}))?;
    let queue = fx.status()?;
    let unchanged = fx.title()?;
    check(
        "timeout ends the old grant without executing or resuming it",
        queue["grantActive"] == false && seen(&unchanged, "real") == 0,
        format!("{queue}; fixture {unchanged}"),
    );
    let recovered = health["watching"] == true && health["enabled"] == true;
    check(
        "the observer recovers only after the old grant ends",
        recovered,
        health.to_string(),
    );
    anyhow::ensure!(recovered, "observer stayed disabled after timeout");
    control.call(
        "inputQueue",
        json!({ "sessionKey": KEY, "displayId": fx.id, "action": "done" }),
    )?;
    Ok(())
}

/// Green: the same click with the user's pointer, once allowed.
fn allowed_click_runs_with_real_pointer(fx: &Fixture, after: &str) -> Result<Home> {
    let control = fx.control;
    let middle = fx.middle;
    let front = probe(&["frontpid"])?;
    let call = control.begin(
        "click",
        json!({ "sessionKey": KEY, "displayId": fx.id, "x": middle.0, "y": middle.1,
                "button": "left", "count": 1, "realInput": true }),
    )?;
    sleep_ms(800);
    let asked = fx.status()?;
    let (x, y) = click_card_button(control, debug_pid().context("no test app")?, "input-allow")?;
    // The grant saves the pointer on Allow, not where it was before the
    // user moved to the card. The outer cleanup restores the original spot.
    let home = Home {
        front,
        pointer: Point { x, y },
    };
    let reply = call.wait();
    let reason = asked["requests"][0]["reason"].as_str().unwrap_or_default();
    check(
        "the click asks the user first, and the request names the click and the app",
        asked["requests"][0]["state"] == "queued"
            && reason.starts_with("Click at (")
            && reason.contains("HIDClick"),
        asked.to_string(),
    );
    sleep_ms(300);
    let now = fx.title()?;
    check(
        "allowed, the click runs with the user's pointer: the button turns green and the call says real_input",
        reply
            .as_ref()
            .is_ok_and(|r| r["route"] == "real_input" && r["waitedSeconds"].as_f64().is_some())
            && seen(&now, "real") == 1
            && seen(&now, "clicks") == 1
            && seen(&now, "down") == seen(after, "down") + 1,
        format!("{now:?} {reply:?}"),
    );
    fx.put_back(&home, "the click")?;
    Ok(home)
}

/// A double click, allowed: one double click, two real presses.
fn allowed_double_click(fx: &Fixture, home: &Home) -> Result<()> {
    let middle = fx.middle;
    let before = fx.title()?;
    let (asked, reply) = fx.answered("input-queue-allow", (middle.0 + 20, middle.1), "left", 2)?;
    sleep_ms(300);
    let now = fx.title()?;
    check(
        "an allowed double click arrives as one double click with the real pointer",
        asked["requests"][0]["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("Double-click at ("))
            && reply.as_ref().is_ok_and(|r| r["route"] == "real_input")
            && seen(&now, "real") == seen(&before, "real") + 2
            && seen(&now, "clicks") == 2,
        format!("{before:?} -> {now:?} {reply:?}"),
    );
    fx.put_back(home, "the double click")
}

/// Allowed ahead with `input_queue`'s request, as an agent does before a
/// press: the press made while the approval lasts starts at once, not
/// at the app's next once-a-second check. Three rounds, as that check's
/// phase is random: its wait, the request's turnMs, stays under 250 ms
/// only a quarter of the time. The run itself is left out, as bringing
/// the window forward takes 0.5 to 1 s under AeroSpace.
fn click_during_approval_starts_at_once(fx: &Fixture, home: &Home) -> Result<()> {
    let control = fx.control;
    let middle = fx.middle;
    let mut rounds = Vec::new();
    for round in 0..3 {
        let before = fx.title()?;
        control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": fx.id, "action": "request",
                "operation": format!("ahead-{round}"), "reason": "Test a press during an approval",
                "timeout": 0 }),
        )?;
        fx.show("input-queue-allow")?;
        // The hand has rested since Allow, so the first loan need not wait.
        sleep_ms(1200);
        let granted = fx.status()?["grantActive"] == true;
        let reply = control.call(
            "click",
            json!({ "sessionKey": KEY, "displayId": fx.id, "x": middle.0 + 10, "y": middle.1,
                    "button": "left", "realInput": true }),
        );
        let turn = reply
            .as_ref()
            .ok()
            .and_then(|r| r["timing"]["turnMs"].as_u64());
        sleep_ms(300);
        let now = fx.title()?;
        let ran = granted
            && reply.as_ref().is_ok_and(|r| r["route"] == "real_input")
            && seen(&now, "real") == seen(&before, "real") + 1;
        rounds.push((turn, ran, format!("{reply:?}")));
        fx.put_back(home, "the click made during an approval")?;
    }
    check(
        "a click made while an approval lasts starts at once: each of three waits under 250 ms for its turn",
        rounds
            .iter()
            .all(|(turn, ran, _)| *ran && turn.is_some_and(|t| t < 250)),
        format!("{rounds:?}"),
    );
    Ok(())
}

/// A right click with the user's pointer is refused at once: the menu it
/// opened would close when the user's front app came back. So is a
/// Control-held left click, which opens the same menu.
fn refused_clicks(fx: &Fixture) -> Result<()> {
    let control = fx.control;
    let middle = fx.middle;
    let before = fx.title()?;
    let right = control.call(
        "click",
        json!({ "sessionKey": KEY, "displayId": fx.id, "x": middle.0 - 20, "y": middle.1,
                "button": "right", "realInput": true }),
    );
    let queue = fx.status()?;
    sleep_ms(300);
    let now = fx.title()?;
    check(
        "a right click with realInput is refused at once, says why and what to use, and sends and queues nothing",
        right.as_ref().is_err_and(|e| {
            let e = e.to_string();
            e.contains("left clicks without Control only") && e.contains("show_menu")
        }) && seen(&now, "down") == seen(&before, "down")
            && queue["requests"]
                .as_array()
                .is_none_or(|r| r.iter().all(|r| r["state"] != "queued")),
        format!("{before:?} -> {now:?} {right:?} {queue}"),
    );

    let control_click = control.call(
        "click",
        json!({ "sessionKey": KEY, "displayId": fx.id, "x": middle.0 - 20, "y": middle.1,
                "modifiers": ["ctrl"], "realInput": true }),
    );
    let now = fx.title()?;
    check(
        "a Control-held left click with realInput is refused the same way and sends nothing",
        control_click
            .as_ref()
            .is_err_and(|e| e.to_string().contains("show_menu"))
            && seen(&now, "down") == seen(&before, "down"),
        format!("{before:?} -> {now:?} {control_click:?}"),
    );
    Ok(())
}

/// A click, declined: nothing is sent at all.
fn declined_click_sends_nothing(fx: &Fixture) -> Result<()> {
    let middle = fx.middle;
    let before = fx.title()?;
    let (_, reply) = fx.answered("input-queue-decline", (middle.0 - 20, middle.1), "left", 1)?;
    sleep_ms(500);
    let now = fx.title()?;
    check(
        "declined, the click reports input_pending and nothing reaches the button, not even a background click",
        reply
            .as_ref()
            .is_err_and(|e| e.to_string().contains("input_pending"))
            && seen(&now, "down") == seen(&before, "down"),
        format!("{before:?} -> {now:?} {reply:?}"),
    );
    Ok(())
}

/// A click whose target changed while the user decided: the fixture
/// turns white, as a list that reordered under the point. Allowed, the
/// loan clicks nothing and tells the agent to look again.
fn changed_target_clicks_nothing(fx: &Fixture, home: &Home, fixture: i64) -> Result<()> {
    let middle = fx.middle;
    let before = fx.title()?;
    let at = (middle.0 - 40, middle.1);
    let call = fx.control.begin(
        "click",
        json!({ "sessionKey": KEY, "displayId": fx.id, "x": at.0, "y": at.1,
                "button": "left", "realInput": true }),
    )?;
    sleep_ms(800);
    std::process::Command::new("/bin/kill")
        .args(["-USR1", &fixture.to_string()])
        .status()?;
    sleep_ms(500);
    fx.show("input-queue-allow")?;
    let reply = call.wait();
    sleep_ms(300);
    let now = fx.title()?;
    check(
        "allowed after what was under the point changed, nothing is clicked and the agent is told to take a new screenshot",
        reply
            .as_ref()
            .is_err_and(|e| e.to_string().contains("Take a new screenshot"))
            && seen(&now, "down") == seen(&before, "down"),
        format!("{before:?} -> {now:?} {reply:?}"),
    );
    fx.put_back(home, "the click that changed")
}
