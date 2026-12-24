//! YOLO's real input (ADR 0025): the grant opens at once, and an armed hold
//! keeps the user's input from revoking it.
//!
//! - With `idleMs` 0, a `real_input` click runs at once, opened by the mode.
//! - The second hold starts 1 s after the first at the soonest.
//! - Keys posted during a loan (a long drag) are discarded by the hard input
//!   lock rather than replayed into the stand-in front app's field (keyholder);
//!   moves posted during it do not take the pointer (the gate of 7.1).
//! - The Stop chord, ⌃⌥⌘., posted during a loan ends it and gives Ask.
//! - With Secure Input on, a request waits.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e yoloinput
//!
//! Manual: it holds your keys for up to 3 s at a time and moves your
//! pointer. Run it when you are away. Makes 1 display. Writes only the e2e
//! instance's `autonomy-e2e.json`, and puts it back.
//! With an input method current, as Pinyin, it selects a plain keyboard
//! layout while it runs, so its keys aren't composed, and puts your input
//! source back.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Holder, Value, allow_on_your_screen, check, e2e_only_main, e2e_println, hid,
    hidclick_app, json, locked, probe, put_back_autonomy, run, set_autonomy_file, sh_lenient, skip,
    sleep_ms, start_test_app, stop_test_app, user_record, wait_glow,
};
use anyhow::{Context, Result, ensure};

const KEY: &str = "yoloinput";
/// kCGEventFlagMaskControl | Alternate | Command.
const CHORD_FLAGS: &str = "1835008";
const PERIOD: &str = "47";

fn main() -> ExitCode {
    e2e_only_main(|| {
        if locked() {
            skip("the screen is locked, and this test moves the real pointer");
        }
        run(|| {
            allow_on_your_screen(
                "keyholder",
                120_000,
                "the stand-in for your front app, on your screen on purpose",
            );
            stop_test_app();
            let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
            let pointer = hid(&["where"])?;
            let front = probe(&["frontpid"])?;
            // The keys it posts are typed as keys, not into an input method.
            let source = agent_screen_tests::plain_keyboard();
            let mut pid = None;
            let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| {
                let control = Control::connect()?;
                let made = control.call(
                "createDisplay",
                json!({ "sessionKey": KEY, "title": "YOLO input", "width": 1280, "height": 800 }),
            )?;
                let id = made["displayId"].clone();
                let result = test(&control, &id, &mut pid);
                control.call("debugActivity", json!({ "clear": true })).ok();
                control
                    .call("debugShow", json!({ "surface": "autonomy-stop" }))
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
                if let Some(pid) = pid {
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

fn where_now() -> (f64, f64) {
    let at = hid(&["where"]).unwrap_or_default();
    let mut parts = at.split_whitespace().filter_map(|p| p.parse().ok());
    (parts.next().unwrap_or(0.0), parts.next().unwrap_or(0.0))
}

fn yolo(control: &Control, holder: &Holder) -> Result<()> {
    control.call("debugShow", json!({ "surface": "autonomy-yolo" }))?;
    let on = control.call("debugShow", json!({ "surface": "autonomy-yolo-confirm" }))?;
    ensure!(on["mode"] == "yolo", "setup: YOLO didn't turn on: {on}");
    // The confirmation's glow preview ends first. Turning YOLO on brought
    // Agent Screen forward, as the user's click in its settings would: the
    // stand-in goes back in front.
    sleep_ms(2200);
    // NSRunningApplication's activate is refused while Agent Screen is in
    // front; System Events' frontmost isn't.
    sh_lenient(
        "/usr/bin/osascript",
        &[
            "-e",
            &format!(
                "tell application \"System Events\" to set frontmost of (first process whose unix id is {}) to true",
                holder.pid()
            ),
        ],
    );
    sleep_ms(800);
    ensure!(
        probe(&["frontpid"])?.trim() == holder.pid().to_string(),
        "setup: the stand-in isn't in front after YOLO came on"
    );
    Ok(())
}

struct Rig<'a> {
    control: &'a Control,
    id: &'a Value,
    middle: (i64, i64),
}

impl Rig<'_> {
    fn status(&self) -> Result<Value> {
        self.control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": self.id, "action": "status" }),
        )
    }

    fn wait_ended(&self) -> Result<Value> {
        let mut queue = self.status()?;
        for _ in 0..60 {
            if queue["grantActive"] == false {
                break;
            }
            sleep_ms(100);
            queue = self.status()?;
        }
        Ok(queue)
    }

    fn click(&self, dx: i64) -> Result<Value> {
        self.control.call(
            "click",
            json!({ "sessionKey": KEY, "displayId": self.id, "x": self.middle.0 + dx, "y": self.middle.1,
                    "button": "left", "count": 1, "realInput": true }),
        )
    }

    fn drag(&self, dy: i64) -> Result<Value> {
        self.control.call(
            "drag",
            json!({ "sessionKey": KEY, "displayId": self.id, "realInput": true,
                    "fromX": self.middle.0 - 150, "fromY": self.middle.1 + dy,
                    "toX": self.middle.0 + 150, "toY": self.middle.1 + dy }),
        )
    }

    fn check_hold_timing(&self) -> Result<()> {
        // At once, even with the hands busy; then a second hold after 1 s.
        let first = self.click(0);
        let second = self.click(10);
        self.wait_ended()?;
        check(
            "with the hands busy, YOLO's real_input click runs at once",
            first.as_ref().is_ok_and(|r| r["route"] == "real_input"),
            format!("{first:?}"),
        );
        let ended = first
            .as_ref()
            .ok()
            .and_then(|r| r["timing"]["endedAt"].as_u64());
        let started = second
            .as_ref()
            .ok()
            .and_then(|r| r["timing"]["startedAt"].as_u64());
        check(
            "the second hold starts 1 s after the first at the soonest",
            ended.zip(started).is_some_and(|(e, s)| s >= e + 950),
            format!("ended {ended:?} started {started:?}"),
        );
        Ok(())
    }

    fn check_loan_drag(&self, holder: &Holder) -> Result<()> {
        // Keys and moves during a loan: a long drag, and the user's input as
        // it goes out.
        sleep_ms(1200);
        let typed_before = holder.text();
        let saved = where_now();
        let (dragged, live, target, during) = std::thread::scope(|scope| {
            let dragging = scope.spawn(|| self.drag(0));
            let live = wait_glow(self.control, "live", 8000);
            hid(&["key", "0"]).ok();
            hid(&["key", "11"]).ok();
            let at = where_now();
            let target = (at.0 + 120.0, at.1 + 160.0);
            hid(&["hover", &target.0.to_string(), &target.1.to_string()]).ok();
            let during = where_now();
            (dragging.join().expect("drag thread"), live, target, during)
        });
        let queue = self.wait_ended()?;
        sleep_ms(500);
        let state = self.control.call("debugAutonomy", json!({}))?;
        let back = where_now();
        check(
            "the drag ran in YOLO's loan, and the user's input didn't stop it",
            live && dragged.as_ref().is_ok_and(|r| r["route"] == "real_input"),
            format!("live {live} {dragged:?}"),
        );
        check(
            "moves posted during the loan don't take the pointer, which comes back after",
            ((during.0 - target.0).abs() > 20.0 || (during.1 - target.1).abs() > 20.0)
                && (back.0 - saved.0).abs() < 1.5
                && (back.1 - saved.1).abs() < 1.5,
            format!("target {target:?} during {during:?} saved {saved:?} back {back:?}"),
        );
        check(
            "the input lock discards keys during the loan and returns the stand-in to front",
            state["armedHold"]["last"]["discarded"].as_u64() >= Some(4)
                && state["armedHold"]["last"]["sent"] == false
                && holder.text() == typed_before
                && probe(&["frontpid"])?.trim() == holder.pid().to_string()
                && queue["grantActive"] == false,
            format!(
                "{typed_before:?} -> {:?}; hold {}; printed {:?}",
                holder.text(),
                state["armedHold"],
                holder.printed()
            ),
        );
        check(
            "a touch doesn't end YOLO",
            state["mode"] == "yolo",
            state["mode"].to_string(),
        );
        sleep_ms(1200);
        Ok(())
    }

    fn check_stop_chord(&self, holder: &Holder) -> Result<()> {
        // Your own app answers the chord too, and would leave its mode.
        let yours = user_record("autonomy")
            .and_then(|(text, _)| serde_json::from_str::<Value>(&text).ok())
            .map_or(Value::Null, |setting| setting["mode"].clone());
        if yours != "ask" {
            e2e_println!("skip the Stop chord: your own app's mode is {yours}, not a known Ask");
            return Ok(());
        }
        // The Stop chord during a loan.
        let typed_before = holder.text();
        let (dragged, live) = std::thread::scope(|scope| {
            let dragging = scope.spawn(|| self.drag(30));
            let live = wait_glow(self.control, "live", 8000);
            if live {
                hid(&["key", PERIOD, CHORD_FLAGS]).ok();
            }
            (dragging.join().expect("drag thread"), live)
        });
        let queue = self.wait_ended()?;
        sleep_ms(500);
        let state = self.control.call("debugAutonomy", json!({}))?;
        check(
            "the Stop chord during a loan ends it and gives Ask",
            live && dragged.is_err()
                && queue["grantActive"] == false
                && state["mode"] == "ask"
                && state["hotkey"] == false,
            format!(
                "{dragged:?} {queue} mode {} hotkey {}",
                state["mode"], state["hotkey"]
            ),
        );
        check(
            "the chord reaches no window",
            holder.text() == typed_before,
            format!("{typed_before:?} -> {:?}", holder.text()),
        );
        self.control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": self.id, "action": "done" }),
        )?;
        Ok(())
    }

    fn check_secure_input(&self, holder: &Holder) -> Result<()> {
        // Secure Input: nothing goes out.
        yolo(self.control, holder)?;
        self.control
            .call("debugActivity", json!({ "idleMs": 0, "secureInput": true }))?;
        let call = self.control.begin(
            "click",
            json!({ "sessionKey": KEY, "displayId": self.id, "x": self.middle.0, "y": self.middle.1,
                "button": "left", "count": 1, "realInput": true }),
        )?;
        sleep_ms(1200);
        let queue = self.status()?;
        let waiting = queue["requests"]
            .as_array()
            .and_then(|r| r.iter().find(|r| r["state"] == "queued"))
            .cloned()
            .unwrap_or_default();
        check(
            "with Secure Input on, the request waits in YOLO too",
            waiting["waitingOn"] == "secureInput" && queue["grantActive"] == false,
            queue.to_string(),
        );
        if !waiting["requestId"].is_null() {
            self.control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": self.id, "action": "withdraw", "requestId": waiting["requestId"] }),
        )?;
        }
        call.wait().ok();
        self.control
            .call("debugActivity", json!({ "clear": true }))?;
        self.control
            .call("debugShow", json!({ "surface": "autonomy-stop" }))?;
        Ok(())
    }
}

fn test(control: &Control, id: &Value, pid: &mut Option<i64>) -> Result<()> {
    let launched = control.call(
        "launchApp",
        json!({
            "sessionKey": KEY, "displayId": id, "app": hidclick_app()?.to_str(),
            "environment": { "HIDCLICK_DISPLAY": id.to_string() },
        }),
    )?;
    *pid = launched["pid"].as_i64();
    let window = launched["window"]["windowId"].clone();
    let list = control.call("listWindows", json!({ "sessionKey": KEY, "displayId": id }))?;
    let w = list["windows"]
        .as_array()
        .and_then(|w| w.iter().find(|w| w["windowId"] == window))
        .cloned()
        .context("the fixture's window")?;
    let middle = (
        w["x"].as_i64().unwrap_or(0) + w["width"].as_i64().unwrap_or(0) / 2,
        w["y"].as_i64().unwrap_or(0) + 28 + (w["height"].as_i64().unwrap_or(0) - 28) / 2,
    );
    let rig = Rig {
        control,
        id,
        middle,
    };

    agent_screen_tests::countdown();
    let holder = Holder::start(120)?;
    sleep_ms(1500);
    holder.activate();
    sleep_ms(500);
    ensure!(
        probe(&["frontpid"])?.trim() == holder.pid().to_string(),
        "setup: the stand-in isn't in front"
    );
    yolo(control, &holder)?;
    control.call("debugActivity", json!({ "idleMs": 0 }))?;

    rig.check_hold_timing()?;
    rig.check_loan_drag(&holder)?;
    rig.check_stop_chord(&holder)?;
    rig.check_secure_input(&holder)?;
    drop(holder);
    Ok(())
}
