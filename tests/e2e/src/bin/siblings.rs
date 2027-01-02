//! Two documents of one native app lie over each other on the display. A
//! click that names the covered one reaches it, and the other goes behind
//! with its sheet. The named window's own sheet, and a dialog that stands
//! alone, stay above it and take the click. While the app is stopped and
//! can't bring the window forward, the click is refused, and so is one beside
//! the named document that the other would take, a click under a document the
//! app doesn't list to Accessibility, and a drag from the other's edge. A
//! double click that closes the named document leaves the one under it open.
//! The user's pointer and front app stay.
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

    /// The same click, and a drag from there, asked for with the user's
    /// pointer.
    fn real_input(&self, window: usize) -> [Result<Value>; 2] {
        let ask = |method, mut params: Value| {
            params["sessionKey"] = json!(KEY);
            params["displayId"] = json!(self.id);
            params["windowId"] = self.windows[window].clone();
            params["realInput"] = json!(true);
            self.control.call(method, params)
        };
        [
            ask("click", json!({ "x": 440, "y": 270 })),
            ask(
                "drag",
                json!({ "fromX": 440, "fromY": 270, "toX": 400, "toY": 270 }),
            ),
        ]
    }

    /// Drag left from just outside the right edge of "second".
    fn drag_edge(&self, window: usize) -> Result<Value> {
        self.control.call(
            "drag",
            json!({
                "sessionKey": KEY, "displayId": self.id, "windowId": self.windows[window],
                "fromX": 982, "fromY": 270, "toX": 922, "toY": 270,
            }),
        )
    }

    /// The width of `window`, if it is on the display.
    fn width(&self, window: usize) -> Result<Option<f64>> {
        let listed = self.control.call(
            "listWindows",
            json!({ "sessionKey": KEY, "displayId": self.id }),
        )?;
        let windows = listed.as_array().or_else(|| listed["windows"].as_array());
        Ok(windows
            .context("the display's windows")?
            .iter()
            .find(|w| w["windowId"] == self.windows[window])
            .and_then(|w| w["width"].as_f64().or_else(|| w["frame"]["width"].as_f64())))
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
    let result = documents(&stage)
        .and_then(|()| attached(&stage))
        .and_then(|()| edges(&stage));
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

fn edges(stage: &Stage) -> Result<()> {
    stage.took(
        "the other document is in front again",
        1,
        ["first clicks=2 sheet=1", "second clicks=4"],
    )?;
    for (signal, stopped, what) in [
        (
            "-INFO",
            false,
            "a click under a document the app doesn't list is refused",
        ),
        (
            "-WINCH",
            false,
            "a click under a document that floats on top is refused",
        ),
        (
            "-WINCH",
            true,
            "so is one while the app doesn't say what floats there",
        ),
    ] {
        stage.signal(signal);
        sleep_ms(300);
        if stopped {
            stage.signal("-STOP");
        }
        let under = stage.click(0, 440);
        let real = stage.real_input(0);
        stage.signal("-CONT");
        stage.signal(signal);
        sleep_ms(300);
        let why = format!("{under:?}");
        check(
            what,
            under.is_err() && why.contains("of the same app is at that point"),
            why,
        );
        for (kind, asked) in ["click", "drag"].into_iter().zip(real) {
            let why = format!("{asked:?}");
            check(
                &format!("{what}: a {kind} with the user's pointer too"),
                asked.is_err() && why.contains("of the same app is at that point"),
                why,
            );
        }
    }

    stage.place(0, 0)?;
    stage.place(1, 500)?;
    let others = stage.drag_edge(0);
    sleep_ms(300);
    let width = stage.width(1)?;
    check(
        "a drag from the edge of another document is refused",
        others.is_err() && width == Some(480.0),
        format!("{width:?}, {others:?}"),
    );
    let own = stage.drag_edge(1);
    sleep_ms(300);
    let width = stage.width(1)?;
    check(
        "the same drag resizes the document it names",
        own.is_ok() && width.is_some_and(|w| w < 460.0),
        format!("{width:?}, {own:?}"),
    );

    stage.place(1, 200)?;
    stage.place(0, 200)?;
    stage.took(
        "the named document is in front of the other",
        0,
        ["first clicks=3 sheet=1", "second clicks=4"],
    )?;
    let closed = stage.control.call(
        "click",
        json!({
            "sessionKey": KEY, "displayId": stage.id, "windowId": stage.windows[0],
            "x": 214, "y": 114, "count": 2,
        }),
    );
    sleep_ms(500);
    let left = (stage.width(0)?, stage.width(1)?);
    check(
        "a double click on Close closes the named document alone",
        left.0.is_none() && left.1.is_some(),
        format!("{left:?}, {closed:?}"),
    );
    Ok(())
}
