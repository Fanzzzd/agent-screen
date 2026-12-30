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
//! - A grant held for a menu ends well before its own time runs out once the
//!   glow loses its displays. After that a click on the old menu sends
//!   nothing, and one on the window beside it is told `noUserScreen`.
//!
//! The run is REAL only with the lid closed as the hardware reads it, the
//! Mac unlocked, and only lit Agent Displays online, read again all along:
//! the first other reading stops the clicks and fails the run. It never
//! opens the lid: `debugAutonomy noUserScreen` stands in for losing the
//! displays, and the output says so.
//!
//! With a screen of yours on it skips, unless `LIDCLOSED_SIMULATE=1`: then
//! `debugAutonomy lidClosed` stands in for the lid, the glow shows on your
//! screens too, and a run with no failure still ends as skipped, since it
//! doesn't show what macOS does with the lid closed.
//!
//! A Mac with its lid closed and no display on sleeps, so with no Agent
//! Display on yet, start it with the lid open and `LIDCLOSED_WAIT=60`: it
//! makes its display first and sends nothing until the lid has been closed
//! for a second. The Mac may still sleep or lock then, and the run fails.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e lidclosed
//!
//! Every click names the windows it may go to, the fixture's and the menu it
//! opened, and Agent Screen sends nothing when another one is at the point
//! (`ownWindows`). After the first failed check no click is asked for.
//!
//! Manual: it holds your keys for up to 8 s at a time and moves your
//! pointer. Run it when you are away. Makes 1 display. Writes only the e2e
//! instance's Autonomy Mode, and puts it back.

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use agent_screen_tests::{
    Control, Lid, Point, Value, beside, check, cursor, e2e_only_main, e2e_println, failed, hid,
    hidclick_app, json, lid, locked, never_ran, probe, put_back_autonomy, request_ids, run,
    set_autonomy_file, skip, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result, bail, ensure};
use parking_lot::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

const KEY: &str = "lidclosed";

fn main() -> ExitCode {
    e2e_only_main(|| {
        if locked() {
            skip("the screen is locked, and this test moves the real pointer");
        }
        let simulate = std::env::var("LIDCLOSED_SIMULATE").is_ok_and(|v| v == "1");
        let wait = std::env::var("LIDCLOSED_WAIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(SETTLE, Duration::from_secs);
        if !simulate && wait <= SETTLE && matches!(lid(), Ok(Lid::ScreenOn)) {
            skip(
                "a screen of yours is on; to close the lid once the run has made its display, set LIDCLOSED_WAIT to the seconds you need",
            );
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
                let result = settled(simulate, wait).and_then(|expected| {
                    watched(&control, &id, &mut pid, simulate, expected)
                });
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
            if simulate && result.is_ok() && failed() == 0 {
                skip(
                    "SIMULATED, nothing failed: no evidence of what macOS does with the lid closed",
                );
            }
            result
        })
    })
}

/// How long the displays may take to settle once the run's own is made.
const SETTLE: Duration = Duration::from_secs(5);

/// The lid and displays this run needs, once they read the same for a
/// second, within `wait`. An error otherwise: nothing was sent yet.
fn settled(simulate: bool, wait: Duration) -> Result<Lid> {
    if wait > SETTLE && !simulate {
        e2e_println!("close the lid within {} s", wait.as_secs());
    }
    let start = Instant::now();
    let mut before = lid();
    loop {
        sleep_ms(1000);
        let now = lid();
        if let (Ok(before), Ok(now)) = (&before, &now)
            && before == now
            && simulate == (*now == Lid::ScreenOn)
        {
            return Ok(now.clone());
        }
        ensure!(
            start.elapsed() < wait,
            "setup: LIDCLOSED_SIMULATE is {simulate}, but the lid reads {now:?}"
        );
        before = now;
    }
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

/// Reads the lid and displays every 100 ms while the test runs, and keeps
/// the first reading that isn't `expected`.
struct Watch {
    expected: Lid,
    broke: Mutex<Option<String>>,
    reads: AtomicU32,
}

impl Watch {
    fn look(&self) {
        let now = lid();
        self.reads.fetch_add(1, Ordering::Relaxed);
        if !now.as_ref().is_ok_and(|now| *now == self.expected) {
            self.broke.lock().get_or_insert(format!("{now:?}"));
        }
    }

    /// Read now too: an error unless every reading was as expected.
    fn steady(&self) -> Result<()> {
        self.look();
        let broke = self.broke.lock();
        ensure!(
            broke.is_none(),
            "the lid or the displays changed: {:?} -> {}",
            self.expected,
            broke.as_deref().unwrap_or_default()
        );
        Ok(())
    }
}

/// `test` with the lid and displays watched from before its first click to
/// after its last.
fn watched(
    control: &Control,
    id: &Value,
    pid: &mut Option<i64>,
    simulate: bool,
    expected: Lid,
) -> Result<()> {
    e2e_println!(
        "{}: {expected:?}",
        if simulate { "SIMULATED" } else { "REAL" }
    );
    let watch = Watch {
        expected,
        broke: Mutex::new(None),
        reads: AtomicU32::new(0),
    };
    // Dropped when the test ends or panics, which ends the watch.
    let (running, ended) = mpsc::channel::<()>();
    let watch = &watch;
    std::thread::scope(move |scope| {
        let _running = running;
        scope.spawn(move || {
            while ended.recv_timeout(Duration::from_millis(100)) == Err(RecvTimeoutError::Timeout) {
                watch.look();
            }
        });
        let result = test(control, id, pid, watch, simulate);
        let steady = watch.steady();
        check(
            "the lid and the displays read the same all along",
            steady.is_ok(),
            format!(
                "{} readings; {steady:?}",
                watch.reads.load(Ordering::Relaxed)
            ),
        );
        result
    })
}

struct Rig<'a> {
    control: &'a Control,
    watch: &'a Watch,
    id: &'a Value,
    window: Value,
    pointer: Point,
    front: String,
}

impl Rig<'_> {
    /// The fixture's window as it is now.
    fn now(&self) -> Result<Value> {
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
        let now = self.now()?;
        Ok(now["title"].as_str().context("its title")?.to_string())
    }

    fn status(&self) -> Result<Value> {
        self.control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": self.id, "action": "status" }),
        )
    }

    /// A `realInput` click at `at`, which goes out only onto one of `own`,
    /// and only while every check so far passed.
    fn click(&self, button: &str, at: (i64, i64), own: &[&Value]) -> Result<Value> {
        ensure!(failed() == 0, "a check failed, so no further click is sent");
        ensure!(
            own.iter().all(|window| window.is_u64()),
            "setup: no window to bind the click to: {own:?}"
        );
        self.watch.steady()?;
        self.control.call(
            "click",
            json!({ "sessionKey": KEY, "displayId": self.id, "x": at.0, "y": at.1,
                    "button": button, "count": 1, "realInput": true, "ownWindows": own }),
        )
    }

    /// A click on the middle of the fixture's window below its title bar.
    fn click_window(&self, button: &str) -> Result<Value> {
        let (x, y) = middle(&self.now()?, 28)?;
        self.click(button, (x, y), &[&self.window])
    }

    /// Each request the queue got since it listed `known`, before and after
    /// it is withdrawn.
    fn withdraw_new(&self, known: &[u64]) -> Result<Vec<(Value, Value)>> {
        let mut asked = Vec::new();
        for id in request_ids(&self.status()?) {
            if known.contains(&id) {
                continue;
            }
            let call = |action: &str| {
                self.control.call(
                    "inputQueue",
                    json!({ "sessionKey": KEY, "displayId": self.id, "action": action, "requestId": id }),
                )
            };
            let request = call("status")?["requests"][0].clone();
            asked.push((request, call("withdraw")?["requests"][0].clone()));
        }
        Ok(asked)
    }

    /// A click on the one item of the menu that a right click opened.
    fn click_item(&self, menu: &Value, own: &[&Value]) -> Result<Value> {
        self.click("left", middle(&menu["frame"], 0)?, own)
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

    /// Wait up to `seconds` for the grant to end and its cleanup to be over.
    fn ended_within(&self, seconds: f64) -> Result<bool> {
        let start = Instant::now();
        loop {
            if self.status()?["grantActive"] == false && self.glow()?["state"] == "off" {
                return Ok(start.elapsed().as_secs_f64() <= seconds);
            }
            if start.elapsed().as_secs_f64() > seconds {
                return Ok(false);
            }
            sleep_ms(50);
        }
    }

    /// Check, once the grant is over, that the pointer and front app are
    /// where they were.
    fn check_put_back(&self, after: &str) -> Result<()> {
        self.ended_within(8.)?;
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

    /// The menu a right click opened, and the grant it holds, read after the
    /// time given with it.
    fn open_menu(&self) -> Result<(Value, Instant, Value)> {
        let clicked = self.click_window("right")?;
        ensure!(
            clicked["route"] == "real_input",
            "the right click: {clicked}"
        );
        let menu = clicked["popup"].clone();
        ensure!(
            menu["windowId"].is_u64() && menu["windowId"] != self.window,
            "the right click opened no menu: {clicked}"
        );
        let mut last = Value::Null;
        for _ in 0..20 {
            let asked = Instant::now();
            last = self.status()?;
            if !last["popupHold"].is_null() {
                return Ok((menu, asked, last));
            }
            sleep_ms(50);
        }
        Ok((menu, Instant::now(), last))
    }
}

/// The middle of `frame` below its top `bar` points.
fn middle(frame: &Value, bar: i64) -> Result<(i64, i64)> {
    let side = |key: &str| frame[key].as_i64().context("a window's frame");
    Ok((
        side("x")? + side("width")? / 2,
        side("y")? + bar + (side("height")? - bar) / 2,
    ))
}

/// A point of window `frame`, below its title bar, clear of `menu`.
fn beside_menu(frame: &Value, menu: &Value) -> Result<(i64, i64)> {
    let side = |of: &Value, key: &str| of[key].as_i64().context("a frame");
    let (x, y) = (side(frame, "x")?, side(frame, "y")?);
    let (width, height) = (side(frame, "width")?, side(frame, "height")?);
    let near = |v: i64, start: &str, size: &str| -> Result<bool> {
        let start = side(menu, start)?;
        Ok((start - CLEAR..start + side(menu, size)? + CLEAR).contains(&v))
    };
    for (px, py) in [(1, 2), (7, 2), (1, 7), (7, 7)] {
        let at = (x + width * px / 8, y + height * py / 8);
        if !(near(at.0, "x", "width")? && near(at.1, "y", "height")?) {
            return Ok(at);
        }
    }
    bail!("setup: the menu {menu} leaves no point of {frame} clear")
}

/// How far from the menu's frame a point is clear of its shadow.
const CLEAR: i64 = 12;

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

fn test(
    control: &Control,
    id: &Value,
    pid: &mut Option<i64>,
    watch: &Watch,
    simulate: bool,
) -> Result<()> {
    control.call("debugAutonomy", json!({ "lidClosed": simulate }))?;
    let agents: Vec<u64> = match &watch.expected {
        Lid::Closed(ids) => ids.iter().copied().map(u64::from).collect(),
        Lid::ScreenOn => probe(&["agentids"])?
            .lines()
            .filter_map(|id| id.parse().ok())
            .collect(),
    };

    let launched = control.call(
        "launchApp",
        json!({ "sessionKey": KEY, "displayId": id, "app": hidclick_app()?.to_str(),
                "environment": { "HIDCLICK_DISPLAY": id.to_string(), "HIDCLICK_MENU": "1" } }),
    )?;
    *pid = Some(launched["pid"].as_i64().context("its pid")?);
    let front = probe(&["frontpid"])?;
    yolo(control)?;
    if probe(&["frontpid"])? != front {
        probe(&["activate", front.trim()])?;
        sleep_ms(500);
    }
    let rig = Rig {
        control,
        watch,
        id,
        window: launched["window"]["windowId"].clone(),
        pointer: cursor(),
        front,
    };
    check_left(&rig, &agents)?;
    check_menu(&rig)?;
    check_picture(&rig)?;
    check_cover_lost(&rig, simulate)
}

fn check_left(rig: &Rig<'_>, agents: &[u64]) -> Result<()> {
    let (clicked, glowed) = beside(Rig::glowed, || rig.click_window("left"));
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
    let (menu, _, held) = rig.open_menu()?;
    let title = rig.title()?;
    check(
        "a right click opens the menu once, and the grant is held for it",
        counts(&title) == [2, 1, 1, 1, 0]
            && !held["popupHold"].is_null()
            && held["grantActive"] == true,
        format!("{title}; hold {}", held["popupHold"]),
    );
    let picked = rig.click_item(&menu, &[&menu["windowId"]]);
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

fn check_picture(rig: &Rig<'_>) -> Result<()> {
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
    Ok(())
}

/// How long the shell may take to see the loss, which without a display
/// event is its once-a-second look, and to clean up.
const END_S: f64 = 2.;

/// How long before the menu's hold runs out the grant must be over.
const MARGIN_S: f64 = 0.5;

fn check_cover_lost(rig: &Rig<'_>, simulate: bool) -> Result<()> {
    e2e_println!(
        "SIMULATED loss: a debug switch takes the glow's displays away; this doesn't test opening the lid"
    );
    // The hold runs out no earlier than `left` seconds after `asked`,
    // however long the calls from here on take.
    let (menu, asked, held) = rig.open_menu()?;
    let left = held["popupHold"]["secondsLeft"]
        .as_f64()
        .context("setup: no pop-up hold")?;
    let before = rig.title()?;
    let known = request_ids(&held);
    let lose = |facts: Value| rig.control.call("debugAutonomy", facts);
    lose(if simulate {
        json!({ "lidClosed": false })
    } else {
        json!({ "noUserScreen": true })
    })?;
    ensure!(
        asked.elapsed().as_secs_f64() + END_S + MARGIN_S < left,
        "setup: too little of the {left} s hold is left after {:.1} s",
        asked.elapsed().as_secs_f64()
    );
    let ended = rig.ended_within(END_S)?;
    let took = asked.elapsed().as_secs_f64();
    check(
        "the grant ends before the menu's hold would",
        ended && took + MARGIN_S < left,
        format!("{took:.1} s after a reading with {left} s left"),
    );
    // Whatever the click finds, no display can show the glow now.
    lose(json!({ "noUserScreen": true }))?;
    ensure!(ended, "a grant still runs; no further click is tried");
    rig.check_put_back("once the glow lost its displays under a held menu")?;
    // Its app no longer in front, the menu may have closed: then the click
    // is refused before the queue is asked.
    let old = rig.click_item(&menu, &[&menu["windowId"], &rig.window]);
    let stopped = rig.withdraw_new(&known)?;
    sleep_ms(500);
    let after = rig.title()?;
    check(
        "a click on the old menu's item sends nothing",
        old.is_err()
            && stopped.len() <= 1
            && stopped
                .iter()
                .all(|(asked, withdrawn)| never_ran("noUserScreen", asked, withdrawn))
            && counts(&before) == counts(&after),
        format!("{before} -> {after}; {old:?}; {stopped:?}"),
    );
    let known = request_ids(&rig.status()?);
    let at = beside_menu(&rig.now()?, &menu["frame"])?;
    let refused = rig.click("left", at, &[&rig.window]);
    let stopped = rig.withdraw_new(&known)?;
    sleep_ms(500);
    let (after, status) = (rig.title()?, rig.status()?);
    check(
        "a click on the window beside it is refused for want of a screen, and nothing is sent",
        refused.is_err()
            && stopped.len() == 1
            && stopped
                .iter()
                .all(|(asked, withdrawn)| never_ran("noUserScreen", asked, withdrawn))
            && counts(&before) == counts(&after)
            && status["grantActive"] == false,
        format!("{before} -> {after}; {refused:?}; {stopped:?}"),
    );
    Ok(())
}
