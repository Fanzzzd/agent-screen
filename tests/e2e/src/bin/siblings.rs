//! Two documents of one native app lie over each other on the display. A
//! click that names the covered one reaches it, and the other goes behind
//! with its sheet. The named window's own sheet, and a dialog that stands
//! alone, stay above it and take the click. While the app is stopped and
//! can't bring the window forward, the click is refused, and so is one beside
//! the named document that the other would take. The user's pointer and front
//! app stay.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e siblings
//!
//! Makes one display.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, check, cursor, find_window_titled, json, kill_ours, our_binary, probe, run_e2e,
    sh_lenient, siblings_app, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use serde_json::Value;

const KEY: &str = "siblings";

fn main() -> ExitCode {
    run_e2e(|| {
        let app = siblings_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&app.to_string_lossy());
        kill_ours(our_binary("Siblings"));
        stop_test_app();
        result
    })
}

/// What a window's title says it took, once it reads `wanted` or a second
/// has passed.
fn told(control: &Control, id: u64, wanted: &str) -> Result<String> {
    let name = wanted.split(' ').next().unwrap_or_default();
    let mut title = String::new();
    for _ in 0..10 {
        title = find_window_titled(control, id, name)?
            .and_then(|w| w["title"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if title == wanted {
            break;
        }
        sleep_ms(100);
    }
    Ok(title)
}

/// The fixture on its display: "first" and "second", at one place.
struct Stage {
    control: Control,
    id: u64,
    pid: String,
    windows: [Value; 2],
}

impl Stage {
    fn open(control: Control, app: &str) -> Result<Self> {
        let display = control.call(
            "createDisplay",
            json!({ "sessionKey": KEY, "title": "Siblings", "width": 1000, "height": 600 }),
        )?;
        let id = display["displayId"].as_u64().context("display id")?;
        let launched = control.call(
            "launchApp",
            json!({ "sessionKey": KEY, "displayId": id, "app": app }),
        )?;
        let pid = launched["pid"].as_u64().context("Siblings' pid")?;
        sleep_ms(1500);
        let window = |name: &str| -> Result<Value> {
            let window = find_window_titled(&control, id, name)?
                .with_context(|| format!("no {name} window on the display"))?;
            Ok(window["windowId"].clone())
        };
        let windows = [window("first")?, window("second")?];
        let stage = Self {
            control,
            id,
            pid: pid.to_string(),
            windows,
        };
        stage.place(0, 200)?;
        stage.place(1, 200)?;
        Ok(stage)
    }

    fn place(&self, window: usize, x: i32) -> Result<()> {
        self.control.call(
            "placeWindow",
            json!({
                "sessionKey": KEY, "displayId": self.id, "windowId": self.windows[window],
                "x": x, "y": 100, "width": 480, "height": 348,
            }),
        )?;
        Ok(())
    }

    /// At 440 across, the click is in both documents, the sheet and the
    /// dialog.
    fn click(&self, window: usize, x: i32) -> Result<Value> {
        self.control.call(
            "click",
            json!({
                "sessionKey": KEY, "displayId": self.id, "windowId": self.windows[window],
                "x": x, "y": 270,
            }),
        )
    }

    fn signal(&self, name: &str) {
        let _ = sh_lenient("/bin/kill", &[name, &self.pid]);
    }

    /// Click in `window`, and compare what two titles say then.
    fn took(&self, what: &str, window: usize, wanted: [&str; 2]) -> Result<()> {
        let clicked = self.click(window, 440);
        let told = |wanted| told(&self.control, self.id, wanted);
        let seen = [told(wanted[0])?, told(wanted[1])?];
        check(
            what,
            clicked.is_ok() && seen == wanted,
            format!("{seen:?}, {clicked:?}"),
        );
        Ok(())
    }
}

fn test(app: &str) -> Result<()> {
    let (pointer, front) = (cursor(), probe(&["front"])?);
    let stage = Stage::open(Control::connect()?, app)?;
    let result = documents(&stage).and_then(|()| attached(&stage));
    let now = (cursor(), probe(&["front"])?);
    check(
        "the user's pointer and front app stay",
        (now.0.x, now.0.y, &now.1) == (pointer.x, pointer.y, &front),
        format!("{pointer:?} {front:?} then {now:?}"),
    );
    let end = json!({ "sessionKey": KEY, "displayId": stage.id });
    stage.control.call("endDisplay", end).ok();
    result
}

fn documents(stage: &Stage) -> Result<()> {
    stage.took(
        "a click that names the covered document reaches it",
        0,
        ["first clicks=1 sheet=0", "second clicks=0"],
    )?;
    stage.took(
        "and back in the other",
        1,
        ["first clicks=1 sheet=0", "second clicks=1"],
    )?;

    stage.signal("-STOP");
    let covered = stage.click(0, 440);
    stage.signal("-CONT");
    sleep_ms(500);
    // Beside each other, both in view.
    stage.place(1, 500)?;
    let beside = stage.click(0, 850);
    stage.place(1, 200)?;
    for (what, refused) in [
        (
            "a click is refused while the app can't bring its window forward",
            covered,
        ),
        (
            "so is a click beside the named document, in the other",
            beside,
        ),
    ] {
        let why = format!("{refused:?}");
        check(
            what,
            refused.is_err() && why.contains("of the same app is at that point"),
            why,
        );
    }
    stage.took(
        "the refused clicks never arrived",
        1,
        ["first clicks=1 sheet=0", "second clicks=2"],
    )
}

fn attached(stage: &Stage) -> Result<()> {
    stage.signal("-USR1");
    sleep_ms(1000);
    stage.took(
        "the named document comes forward with its sheet, which takes the click",
        0,
        ["first clicks=1 sheet=1", "second clicks=2"],
    )?;
    stage.took(
        "the sheet goes behind with its document",
        1,
        ["first clicks=1 sheet=1", "second clicks=3"],
    )?;
    stage.signal("-USR1");
    sleep_ms(1000);

    stage.signal("-USR2");
    sleep_ms(500);
    stage.took(
        "a dialog that stands alone stays above the named document",
        0,
        ["dialog clicks=1", "first clicks=1 sheet=1"],
    )?;
    stage.signal("-USR2");
    sleep_ms(500);
    stage.took(
        "with the dialog gone, the named document takes the click",
        0,
        ["first clicks=2 sheet=1", "second clicks=3"],
    )
}
