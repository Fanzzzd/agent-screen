//! A window that jumps to the user's screen because of a real click (#701).
//! The fixture, tools/hidclick.swift, moves its own window there after the
//! first click it takes. Moved once, the window comes back to its Agent
//! Display. Moved again each time, it is put back twice and then stays on
//! the user's screen as a stray. When the user's mouse moves before the
//! jump, or the user takes the window back while it is watched, Agent
//! Screen leaves it alone. Each escape is one line in the log, without the
//! window's title.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e clickescape
//!
//! Makes 1 display. Moves your pointer five times: keep your hands off the
//! mouse and keyboard while the sign says so.

use std::path::PathBuf;
use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, allow_on_your_screen, check, cursor, e2e_main, hid, hidclick_app, json, locked,
    out, probe, run, skip, sleep_ms, start_test_app, window_on_display, windows_of, within,
};
use anyhow::{Context, Result};

const KEY: &str = "clickescape";

/// The test app's own log: its warnings aren't in `displays-e2e.log`.
fn app_log() -> PathBuf {
    out().join("clickescape-app.log")
}

fn app_log_text() -> String {
    fs_err::read_to_string(app_log()).unwrap_or_default()
}

/// Longer than the watch after a click.
const WATCH_MS: u64 = 3500;

fn main() -> ExitCode {
    e2e_main(|| {
        if locked() {
            skip("the screen is locked, and this test moves the real pointer");
        }
        // SAFETY: set before any thread starts.
        unsafe { std::env::set_var("E2E_LOG", app_log()) };
        run(|| {
            // Settings no other script uses, so a test app already running
            // without this log restarts.
            start_test_app(&[("AGENTSCREEN_LANG", "en"), ("AGENTSCREEN_LOG_ALL", "1")])?;
            let control = Control::connect()?;
            let made = control.call(
                "createDisplay",
                json!({ "sessionKey": KEY, "title": "Click escape", "width": 1280, "height": 800 }),
            )?;
            let display = made["displayId"].as_u64().context("displayId")?;
            let pointer = cursor();
            let front = probe(&["frontpid"])?;
            let result = test(&control, display);
            control
                .call(
                    "endDisplay",
                    json!({ "sessionKey": KEY, "displayId": display }),
                )
                .ok();
            hid(&["warp", &pointer.x.to_string(), &pointer.y.to_string()]).ok();
            if probe(&["frontpid"])? != front {
                probe(&["activate", front.trim()])?;
            }
            result
        })
    })
}

fn test(control: &Control, display: u64) -> Result<()> {
    allow_on_your_screen(
        "HIDClick",
        u64::MAX,
        "the fixture moves its window there itself",
    );
    one_escape_is_undone(control, display)?;
    a_window_that_keeps_leaving_stays(control, display)?;
    the_users_mouse_ends_the_watch(control, display)?;
    a_window_taken_back_stays_with_the_user(control, display)
}

/// One run of the fixture; it quits when dropped.
struct Fixture<'a> {
    control: &'a Control,
    display: u64,
    pid: u32,
    window: u64,
    middle: (i64, i64),
    log_from: usize,
    counts_file: PathBuf,
}

impl Drop for Fixture<'_> {
    fn drop(&mut self) {
        std::process::Command::new("/bin/kill")
            .arg(self.pid.to_string())
            .status()
            .ok();
        within(5, || {
            windows_of(self.pid).iter().all(|w| w.id != self.window)
        });
    }
}

impl<'a> Fixture<'a> {
    fn launch(control: &'a Control, display: u64, escape: &[(&str, &str)]) -> Result<Self> {
        let app = hidclick_app()?;
        let counts_file = out().join("clickescape-counts.txt");
        let mut environment = json!({
            "HIDCLICK_DISPLAY": display.to_string(),
            "HIDCLICK_OUT": counts_file.to_str(),
        });
        for (name, value) in escape {
            environment[*name] = json!(value);
        }
        let launched = control.call(
            "launchApp",
            json!({ "sessionKey": KEY, "displayId": display, "app": app.to_str(),
                    "environment": environment }),
        )?;
        let window = launched["window"]["windowId"]
            .as_u64()
            .context("the fixture has no window")?;
        let pid = u32::try_from(launched["pid"].as_u64().context("pid")?)?;
        let list = control.call(
            "listWindows",
            json!({ "sessionKey": KEY, "displayId": display }),
        )?;
        let frame = list["windows"]
            .as_array()
            .and_then(|w| w.iter().find(|w| w["windowId"] == window))
            .context("the fixture's window is not on the display")?;
        let at = |key: &str| frame[key].as_i64().context("frame");
        // The button fills the window below its title bar.
        let middle = (
            at("x")? + at("width")? / 2,
            at("y")? + 28 + (at("height")? - 28) / 2,
        );
        Ok(Self {
            control,
            display,
            pid,
            window,
            middle,
            log_from: app_log_text().len(),
            counts_file,
        })
    }

    /// A real click on the button, allowed as the card's Allow does.
    fn click(&self) -> Result<Value> {
        let call = self.control.begin(
            "click",
            json!({ "sessionKey": KEY, "displayId": self.display,
                    "x": self.middle.0, "y": self.middle.1, "realInput": true }),
        )?;
        sleep_ms(800);
        self.control.call(
            "debugShow",
            json!({ "sessionKey": KEY, "surface": "input-queue-allow",
                    "displayId": self.display }),
        )?;
        let reply = call.wait()?;
        anyhow::ensure!(
            reply["route"] == "real_input",
            "the click did not use the real pointer: {reply}"
        );
        Ok(reply)
    }

    fn home(&self) -> bool {
        window_on_display(self.pid, self.window, self.display)
    }

    /// What the fixture counted, as in its window's title.
    fn counts(&self) -> String {
        fs_err::read_to_string(&self.counts_file).unwrap_or_default()
    }

    /// How often the fixture moved its own window away.
    fn escapes(&self) -> Option<i64> {
        self.counts()
            .split_whitespace()
            .find_map(|part| part.strip_prefix("escapes=")?.parse().ok())
    }

    /// The actions of this window's escape lines, in order.
    fn logged(&self) -> Vec<String> {
        self.lines()
            .iter()
            .filter_map(|line| line.split("action=").nth(1).map(|a| a.trim().to_string()))
            .collect()
    }

    fn lines(&self) -> Vec<String> {
        let window = format!(" window={} ", self.window);
        app_log_text()
            .get(self.log_from..)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("real_input escape: ") && line.contains(&window))
            .map(str::to_string)
            .collect()
    }

    fn is_stray(&self) -> Result<bool> {
        let list = self.control.call(
            "listWindows",
            json!({ "sessionKey": KEY, "displayId": self.display, "strays": true }),
        )?;
        Ok(list["windows"]
            .as_array()
            .is_some_and(|w| w.iter().any(|w| w["windowId"] == self.window)))
    }
}

fn one_escape_is_undone(control: &Control, display: u64) -> Result<()> {
    let fx = Fixture::launch(control, display, &[("HIDCLICK_ESCAPE", "once")])?;
    fx.click()?;
    let left = within(2, || fx.escapes() == Some(1));
    let back = within(2, || fx.home());
    sleep_ms(WATCH_MS);
    check(
        "a window that jumps to your screen after a real click comes back to its display and stays",
        left && back && fx.home() && fx.escapes() == Some(1),
        format!("{:?} {:?}", fx.counts(), fx.logged()),
    );
    let lines = fx.lines();
    check(
        "the escape is one log line with both places and no window title",
        fx.logged() == ["put_back_1"]
            && lines.iter().all(|l| {
                ["before={frame=", "after={frame=", "record=true", "mover="]
                    .iter()
                    .all(|part| l.contains(part))
                    && !l.contains("HID down=")
            }),
        format!("{lines:?}"),
    );
    Ok(())
}

fn a_window_that_keeps_leaving_stays(control: &Control, display: u64) -> Result<()> {
    let fx = Fixture::launch(control, display, &[("HIDCLICK_ESCAPE", "always")])?;
    fx.click()?;
    sleep_ms(WATCH_MS);
    let stray = fx.is_stray()?;
    check(
        "a window that leaves every time is put back twice, then stays on your screen as a stray",
        fx.escapes() == Some(3)
            && !fx.home()
            && stray
            && fx.logged() == ["put_back_1", "put_back_2", "left_keeps_leaving"],
        format!("{:?} stray {stray} {:?}", fx.counts(), fx.logged()),
    );
    Ok(())
}

fn the_users_mouse_ends_the_watch(control: &Control, display: u64) -> Result<()> {
    let fx = Fixture::launch(
        control,
        display,
        &[("HIDCLICK_ESCAPE", "once"), ("HIDCLICK_ESCAPE_MS", "2500")],
    )?;
    fx.click()?;
    // An untagged move, as the user's own mouse makes.
    let at = cursor();
    hid(&["hover", &(at.x + 40.0).to_string(), &at.y.to_string()])?;
    let moved_first = fx.escapes() == Some(0);
    let left = within(3, || fx.escapes() == Some(1));
    sleep_ms(WATCH_MS);
    check(
        "after your mouse moves, a window that jumps to your screen is not put back",
        moved_first
            && left
            && !fx.home()
            && !fx
                .logged()
                .iter()
                .any(|action| action.starts_with("put_back")),
        format!(
            "moved first {moved_first}, {:?} {:?}",
            fx.counts(),
            fx.logged()
        ),
    );
    Ok(())
}

fn a_window_taken_back_stays_with_the_user(control: &Control, display: u64) -> Result<()> {
    let fx = Fixture::launch(control, display, &[])?;
    fx.click()?;
    let was_home = fx.home();
    control.call(
        "debugTakeBack",
        json!({ "sessionKey": KEY, "displayId": display, "windowId": fx.window }),
    )?;
    let left = within(2, || !fx.home());
    sleep_ms(WATCH_MS);
    check(
        "a window you take back while it is watched stays on your screen",
        was_home && left && !fx.home() && fx.logged().is_empty(),
        format!(
            "home before {was_home}, {:?} {:?}",
            fx.counts(),
            fx.logged()
        ),
    );
    Ok(())
}
