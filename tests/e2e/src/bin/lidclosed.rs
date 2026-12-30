//! Real clicks with the lid closed and only Agent Displays left on: the Red
//! Glow shows on every Agent Display, and YOLO's `real_input` clicks run
//! under it.
//!
//! - A left click reaches the fixture once, with one press.
//! - A right click opens the fixture's menu, whose Popup Hold keeps the
//!   grant, and a click on the menu's item picks it once.
//! - The agent's screenshots leave the glow out.
//! - After each grant the pointer and the front app are back, and the glow
//!   is off.
//! - A grant held for a menu ends when the lid opens (simulated runs) or
//!   no screen can show the glow (real ones), and nothing more is sent.
//!
//! With the lid really closed it uses the displays as they are, and says
//! so. With a screen of yours on, `debugAutonomy lidClosed` stands in for
//! the lid: the app reads your screens as gone, though the glow still shows
//! on them too. That run doesn't show that macOS delivers real input with
//! the lid closed.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e lidclosed
//!
//! Manual: it holds your keys for up to 3 s at a time and moves your
//! pointer. Run it when you are away. Makes 1 display. Writes only the e2e
//! instance's Autonomy Mode, and puts it back.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use agent_screen_model::model::DisplayRole;
use agent_screen_tests::{
    Control, Point, Value, check, cursor, e2e_only_main, e2e_println, hid, hidclick_app, json,
    locked, online_displays, probe, put_back_autonomy, run, set_autonomy_file, skip, sleep_ms,
    start_test_app, stop_test_app,
};
use anyhow::{Context, Result, ensure};

const KEY: &str = "lidclosed";

fn main() -> ExitCode {
    e2e_only_main(|| {
        if locked() {
            skip("the screen is locked, and this test moves the real pointer");
        }
        run(|| {
            stop_test_app();
            let (pointer, front) = (cursor(), probe(&["frontpid"])?);
            let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
            let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| {
                let control = Control::connect()?;
                let made = control.call(
                    "createDisplay",
                    json!({ "sessionKey": KEY, "title": "Lid closed", "width": 1280, "height": 800 }),
                )?;
                let id = made["displayId"].clone();
                let mut pid = None;
                let result = test(&control, &id, &mut pid);
                for (method, params) in [
                    (
                        "inputQueue",
                        json!({ "sessionKey": KEY, "displayId": id, "action": "done" }),
                    ),
                    ("debugShow", json!({ "surface": "autonomy-stop" })),
                    ("debugShow", json!({ "surface": "autonomy-ask" })),
                    ("debugAutonomy", json!({ "lidClosed": false, "noUserScreen": false })),
                    ("debugActivity", json!({ "clear": true })),
                ] {
                    control.call(method, params).ok();
                }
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
            hid(&["warp", &pointer.x.to_string(), &pointer.y.to_string()]).ok();
            if probe(&["frontpid"]).unwrap_or_default() != front {
                probe(&["activate", front.trim()]).ok();
            }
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
        .unwrap_or(-1)
}

fn counts(title: &str) -> [i64; 5] {
    ["down", "real", "clicks", "right", "picked"].map(|key| seen(title, key))
}

struct Rig<'a> {
    control: &'a Control,
    id: &'a Value,
    window: Value,
    middle: (i64, i64),
    pointer: Point,
    front: String,
}

impl Rig<'_> {
    fn title(&self) -> Result<String> {
        let list = self.control.call(
            "listWindows",
            json!({ "sessionKey": KEY, "displayId": self.id }),
        )?;
        list["windows"]
            .as_array()
            .and_then(|w| w.iter().find(|w| w["windowId"] == self.window))
            .and_then(|w| w["title"].as_str())
            .map(str::to_string)
            .context("the fixture's window left the display")
    }

    fn status(&self) -> Result<Value> {
        self.control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": self.id, "action": "status" }),
        )
    }

    fn click(&self, button: &str, (dx, dy): (i64, i64)) -> Result<Value> {
        self.control.call(
            "click",
            json!({ "sessionKey": KEY, "displayId": self.id,
                    "x": self.middle.0 + dx, "y": self.middle.1 + dy,
                    "button": button, "count": 1, "realInput": true }),
        )
    }

    fn glow(&self) -> Result<Value> {
        self.control.call("debugGlow", json!({ "alpha": false }))
    }

    fn shot(&self) -> Result<Value> {
        let shot = self.control.call(
            "screenshot",
            json!({ "sessionKey": KEY, "displayId": self.id, "format": "png" }),
        )?;
        Ok(shot["data"].clone())
    }

    /// Wait for the grant to end and its cleanup to be over, then check
    /// that the pointer and front app are where they were.
    fn check_put_back(&self, after: &str) -> Result<()> {
        for _ in 0..80 {
            if self.status()?["grantActive"] == false && self.glow()?["state"] == "off" {
                break;
            }
            sleep_ms(100);
        }
        let (at, front) = (cursor(), probe(&["frontpid"])?);
        let glow = self.glow()?;
        check(
            &format!("{after}, the pointer and front app are back, and the glow is off"),
            (at.x - self.pointer.x).abs() < 1.5
                && (at.y - self.pointer.y).abs() < 1.5
                && front == self.front
                && glow["state"] == "off",
            format!(
                "pointer {:?} -> {at:?}, front {} -> {}, glow {}",
                self.pointer,
                self.front.trim(),
                front.trim(),
                glow["state"]
            ),
        );
        Ok(())
    }

    /// The displays the glow showed on, as sampled until `stop` is set.
    fn glowed(stop: &AtomicBool) -> Vec<u64> {
        let Ok(control) = Control::connect() else {
            return Vec::new();
        };
        let mut most = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            if let Ok(glow) = control.call("debugGlow", json!({ "alpha": false })) {
                let shown = shown_on(&glow);
                if shown.len() > most.len() {
                    most = shown;
                }
            }
            sleep_ms(20);
        }
        most
    }

    /// The right click's menu, and the grant it holds.
    fn open_menu(&self) -> Result<Value> {
        let clicked = self.click("right", (0, 0))?;
        ensure!(
            clicked["route"] == "real_input",
            "the right click: {clicked}"
        );
        for _ in 0..20 {
            let status = self.status()?;
            if !status["popupHold"].is_null() {
                return Ok(status);
            }
            sleep_ms(50);
        }
        self.status()
    }
}

/// The displays `debugGlow` finds a visible glow window on.
fn shown_on(glow: &Value) -> Vec<u64> {
    glow["screens"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["visible"] == true && s["ignoresMouse"] == true)
        .filter_map(|s| s["displayId"].as_u64())
        .collect()
}

fn yolo(control: &Control) -> Result<()> {
    control.call("debugShow", json!({ "surface": "autonomy-yolo" }))?;
    let on = control.call("debugShow", json!({ "surface": "autonomy-yolo-confirm" }))?;
    ensure!(on["mode"] == "yolo", "setup: YOLO didn't turn on: {on}");
    // The confirmation's glow preview ends first.
    sleep_ms(2200);
    Ok(())
}

fn test(control: &Control, id: &Value, pid: &mut Option<i64>) -> Result<()> {
    let of = |role: DisplayRole| -> Result<Vec<u64>> {
        Ok(online_displays()?
            .into_iter()
            .filter(|d| d.role == role)
            .map(|d| d.id)
            .collect())
    };
    let simulated = !of(DisplayRole::User)?.is_empty();
    e2e_println!(
        "{}",
        if simulated {
            "SIMULATED: a screen of yours is on; this run doesn't show what macOS does with the lid closed"
        } else {
            "REAL: no screen of yours is online"
        }
    );
    control.call("debugAutonomy", json!({ "lidClosed": simulated }))?;

    let launched = control.call(
        "launchApp",
        json!({ "sessionKey": KEY, "displayId": id, "app": hidclick_app()?.to_str(),
                "environment": { "HIDCLICK_DISPLAY": id.to_string(), "HIDCLICK_MENU": "1" } }),
    )?;
    *pid = Some(launched["pid"].as_i64().context("its pid")?);
    let frame = &launched["window"];
    let side = |key: &str| frame[key].as_i64().context("the window's frame");
    let front = probe(&["frontpid"])?;
    yolo(control)?;
    if probe(&["frontpid"])? != front {
        probe(&["activate", front.trim()])?;
        sleep_ms(500);
    }
    let rig = Rig {
        control,
        id,
        window: frame["windowId"].clone(),
        middle: (
            side("x")? + side("width")? / 2,
            side("y")? + 28 + (side("height")? - 28) / 2,
        ),
        pointer: cursor(),
        front,
    };
    check_left(&rig, &of(DisplayRole::Agent)?)?;
    check_menu(&rig)?;
    check_lid_opens(&rig, simulated)
}

fn check_left(rig: &Rig<'_>, agents: &[u64]) -> Result<()> {
    let stop = AtomicBool::new(false);
    let (clicked, glowed) = std::thread::scope(|scope| {
        let watcher = scope.spawn(|| Rig::glowed(&stop));
        let clicked = rig.click("left", (0, 0));
        stop.store(true, Ordering::Relaxed);
        (clicked, watcher.join().unwrap_or_default())
    });
    sleep_ms(300);
    let title = rig.title()?;
    check(
        "a left click reaches the app as one real press",
        clicked.as_ref().is_ok_and(|r| r["route"] == "real_input")
            && counts(&title) == [1, 1, 1, 0, 0],
        format!("{title}; {clicked:?}"),
    );
    check(
        "the glow showed on every Agent Display meanwhile",
        !agents.is_empty() && agents.iter().all(|id| glowed.contains(id)),
        format!("agent displays {agents:?}, glow on {glowed:?}"),
    );
    rig.check_put_back("after the left click")
}

fn check_menu(rig: &Rig<'_>) -> Result<()> {
    let held = rig.open_menu()?;
    let title = rig.title()?;
    check(
        "a right click opens the menu once, and the grant is held for it",
        counts(&title) == [2, 1, 1, 1, 0]
            && !held["popupHold"].is_null()
            && held["grantActive"] == true,
        format!("{title}; hold {}", held["popupHold"]),
    );
    // Below and right of the pointer, where AppKit opens a context menu.
    let picked = rig.click("left", (40, 14));
    sleep_ms(500);
    let title = rig.title()?;
    check(
        "a click on the menu's item picks it once",
        picked.as_ref().is_ok_and(|r| r["route"] == "real_input")
            && counts(&title) == [2, 1, 1, 1, 1],
        format!("{title}; {picked:?}"),
    );
    rig.control.call(
        "inputQueue",
        json!({ "sessionKey": KEY, "displayId": rig.id, "action": "done" }),
    )?;
    rig.check_put_back("after the menu")
}

fn check_lid_opens(rig: &Rig<'_>, simulated: bool) -> Result<()> {
    let plain = rig.shot()?;
    rig.control
        .call("debugShow", json!({ "surface": "glow-live" }))?;
    sleep_ms(500);
    let (under, glow) = (rig.shot()?, rig.glow()?);
    rig.control
        .call("debugShow", json!({ "surface": "glow-off" }))?;
    check(
        "the agent's screenshot leaves the glow out",
        plain.is_string() && plain == under && !shown_on(&glow).is_empty(),
        format!("same picture {}, glow {glow}", plain == under),
    );

    let held = rig.open_menu()?;
    ensure!(
        !held["popupHold"].is_null(),
        "setup: no pop-up hold: {held}"
    );
    let before = rig.title()?;
    rig.control.call(
        "debugAutonomy",
        if simulated {
            json!({ "lidClosed": false })
        } else {
            json!({ "noUserScreen": true })
        },
    )?;
    rig.check_put_back("once the glow lost its screens under a held menu")?;
    sleep_ms(1500);
    let (after, status) = (rig.title()?, rig.status()?);
    check(
        "nothing more was sent, and no grant opened again",
        counts(&before) == counts(&after) && status["grantActive"] == false,
        format!("{before} -> {after}; {status}"),
    );
    Ok(())
}
