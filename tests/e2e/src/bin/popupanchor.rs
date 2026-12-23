//! A Qt search box's results stay under the box (#702), on the display
//! `launch_app` put the app on, on the session's second display once
//! `place_window` moved the window there, and on the first again once it
//! moved back. The first display's catch kept the app, and moved each new
//! pop-up to that display's middle. An ordinary window the app opens after
//! each move lands on the display the app moved to, not on the user's.
//!
//! The results and the window open by themselves, as ones that come from a
//! server do (`QTLIST_ASK` in tools/qtlist.py). Input on the second display
//! would hide the bug: the first display's catch leaves a window alone
//! while another display of the session is being driven.
//!
//! Qt counts each show and hide of its results, and every check waits for
//! the count to go up by one, so no pop-up is checked twice and one that
//! never opens or closes fails.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e popupanchor
//!
//! Makes 2 displays. No pointer or keyboard input. The Qt app comes to the
//! front for a moment as it starts, so keep your hands off. The first run downloads `PySide6` into target/e2e/qtenv.

use std::cell::Cell;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Frame, McpClient, Rect, allow_on_your_screen, bounds_of, check, json, kill_ours, our_binary,
    out, pid_of, qt_list_app, run_e2e_en, skip, sleep_ms, window_on_display, windows_of, within,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

/// Longer than ADR 0007's 3 s after an action, so what opens next opens
/// with neither display being driven.
const QUIET_MS: u64 = 3300;

/// The level of a pop-up menu window, Qt's completer's too.
const POPUP_LAYER: i64 = 101;

fn main() -> ExitCode {
    run_e2e_en(|| {
        let result = test();
        // The app goes before its displays do.
        kill_ours(our_binary("QtList"));
        sleep_ms(500);
        result
    })
}

fn test() -> Result<()> {
    let Some(app) = qt_list_app()? else {
        skip("no PySide6 for the Qt app; see the line above");
    };
    allow_on_your_screen(
        "QtList",
        800,
        "Qt shows each window where it likes until Agent Screen moves it, as in viewerqt",
    );
    let file = |name: &str| out().join(format!("popupanchor.{name}"));
    let (state, ask, log) = (file("json"), file("ask"), file("log"));
    for old in [&state, &ask, &log] {
        fs_err::remove_file(old).ok();
    }

    let client = McpClient::start(&[])?;
    let display = |new: bool| -> Result<u64> {
        client
            .call(
                "create_display",
                json!({ "title": "Pop-up anchor", "new": new }),
            )?
            .display_id()
            .context("create_display gave no display_id")
    };
    let (first, second) = (display(false)?, display(true)?);
    let started = Instant::now();
    let launched = client.call(
        "launch_app",
        json!({
            "display_id": first,
            "app": app,
            "environment": {
                "QTLIST_STATE": state,
                "QTLIST_ASK": ask,
                "QTLIST_LOG": log,
            },
        }),
    )?;
    let window = launched
        .window()
        .context("launch_app gave no window")?
        .window_id;
    let list = List {
        pid: pid_of(&our_binary("QtList").to_string_lossy()).context("no QtList running")?,
        window,
        state,
        ask,
        asked: Cell::new(0),
    };
    let place = |from: u64, to: u64, name: &str| -> Result<()> {
        let moved = client.call(
            "place_window",
            json!({ "display_id": to, "window_id": window }),
        )?;
        check(
            &format!("place_window moves the window to {name}"),
            moved.get("moved_from") == &json!(from) && window_on_display(list.pid, window, to),
            moved.text(),
        );
        sleep_ms(QUIET_MS);
        Ok(())
    };

    list.check_popup("on the display the app started on", first)?;
    place(first, second, "the second display")?;
    for time in ["first", "second"] {
        list.check_popup(
            &format!("on the display the window moved to, the {time} time,"),
            second,
        )?;
    }
    list.check_window("after the move", second)?;
    place(second, first, "the first display again")?;
    list.check_window("after the move back", first)?;
    list.check_popup("on the display the window moved back to", first)?;
    check(
        "every check ran inside the app's 30 s cold start",
        started.elapsed() < Duration::from_secs(30),
        format!("{:?}", started.elapsed()),
    );
    client.close();
    Ok(())
}

struct List {
    pid: u32,
    window: u64,
    state: PathBuf,
    ask: PathBuf,
    /// The number of the last thing asked of the app.
    asked: Cell<u64>,
}

/// How often the results have shown and hidden, by Qt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Count {
    shows: u64,
    hides: u64,
}

impl List {
    fn state(&self) -> Value {
        fs_err::read_to_string(&self.state)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    fn count(&self) -> Result<Count> {
        let state = self.state();
        let of = |what: &str| {
            state[what]
                .as_u64()
                .with_context(|| format!("no {what} in the Qt app's state: {state}"))
        };
        Ok(Count {
            shows: of("shows")?,
            hides: of("hides")?,
        })
    }

    /// Have the app do `what`, and wait until it has.
    fn ask(&self, what: &str) -> Result<()> {
        let number = self.asked.get() + 1;
        self.asked.set(number);
        let new = self.ask.with_extension("ask.new");
        fs_err::write(&new, format!("{number} {what}"))?;
        fs_err::rename(&new, &self.ask)?;
        ensure!(
            within(5, || self.state()["asked"] == json!(number)),
            "the Qt app never did {what:?}: {}",
            self.state()
        );
        Ok(())
    }

    fn main(&self) -> Option<Rect> {
        let shown = windows_of(self.pid);
        shown.iter().find(|w| w.id == self.window).map(rect)
    }

    fn popup(&self) -> Option<Rect> {
        let shown = windows_of(self.pid);
        shown.iter().find(|w| w.layer == POPUP_LAYER).map(rect)
    }

    /// The app's ordinary windows but the one it started with.
    fn others(&self) -> Vec<Frame> {
        let mut shown = windows_of(self.pid);
        shown.retain(|w| w.id != self.window && w.layer == 0);
        shown
    }

    /// The results open once, stay under the search box, and so on
    /// `display`, and close once. The frames are the window list's: Qt's
    /// own global ones go stale once its window is moved.
    fn check_popup(&self, place: &str, display: u64) -> Result<()> {
        let [x, y, w, h] = bounds_of(display)?;
        let before = self.count()?;
        ensure!(
            before.shows == before.hides && self.popup().is_none(),
            "results are still up before the ones {place}: {before:?}"
        );
        let up = Count {
            shows: before.shows + 1,
            ..before
        };
        self.ask("results")?;
        let shown = within(5, || {
            self.popup().is_some() && self.count().is_ok_and(|now| now == up)
        });
        ensure!(
            check(
                &format!("the results {place} open"),
                shown,
                format!("{before:?}, then {:?}", self.count()?),
            ),
            "no results to check"
        );
        // Past the longest wait of a catch, and Qt's own late move.
        sleep_ms(600);
        let state = self.state();
        let seen = self.main().zip(self.popup());
        let anchored = seen.is_some_and(|(main, popup)| {
            let part = |of: &str, i: usize| state[of][i].as_f64().unwrap_or(f64::NAN);
            // The box's bottom left corner inside the window, by Qt.
            let left = main[0] + part("search", 0) - part("window", 0);
            let under = main[1] + part("search", 1) + part("search", 3) - part("window", 1);
            (popup[0] - left).abs() <= 4.0
                && (popup[1] - under).abs() <= 4.0
                && popup[0] >= x
                && popup[0] + popup[2] <= x + w
                && popup[1] >= y
                && popup[1] + popup[3] <= y + h
        });
        check(
            &format!("the results {place} stay under their field"),
            anchored && self.count()? == up,
            format!(
                "display {:?}, window and pop-up {seen:?}, Qt {state}",
                [x, y, w, h]
            ),
        );
        let down = Count {
            hides: before.hides + 1,
            ..up
        };
        self.ask("hide")?;
        let hidden = within(5, || {
            self.popup().is_none() && self.count().is_ok_and(|now| now == down)
        });
        ensure!(
            check(
                &format!("the results {place} close"),
                hidden,
                format!("{up:?}, then {:?}", self.count()?),
            ),
            "the results stayed up"
        );
        Ok(())
    }

    /// An ordinary window the app opens on the user's screen comes to
    /// `display` and stays there.
    fn check_window(&self, when: &str, display: u64) -> Result<()> {
        ensure!(
            self.others().is_empty(),
            "another window is up {when}: {:?}",
            self.others()
        );
        self.ask("window")?;
        ensure!(
            within(3, || !self.others().is_empty()),
            "the Qt app opened no window {when}"
        );
        let there = || {
            let others = self.others();
            others.len() == 1 && window_on_display(self.pid, others[0].id, display)
        };
        let landed = within(3, there);
        sleep_ms(600);
        check(
            &format!("a window the app opens {when} lands on its display"),
            landed && there(),
            format!(
                "display {:?}, windows {:?}",
                bounds_of(display)?,
                self.others()
            ),
        );
        self.ask("close")?;
        ensure!(
            within(3, || self.others().is_empty()),
            "the Qt app's window stayed up {when}"
        );
        Ok(())
    }
}

fn rect(w: &Frame) -> Rect {
    [w.x, w.y, w.width, w.height]
}
