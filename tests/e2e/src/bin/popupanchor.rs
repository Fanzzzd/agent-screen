//! A Qt search box's results stay under the box (#702), on the display
//! `launch_app` put the app on and on the session's second display once
//! `place_window` moved the window there. The first display's catch kept
//! the app, and moved each new pop-up to that display's middle.
//!
//! The results open by themselves every few seconds, as ones that come
//! from a server do (`QTLIST_REOPEN_MS` in tools/qtlist.py). Input on the
//! second display would hide the bug: the first display's catch leaves a
//! window alone while another display of the session is being driven.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e popupanchor
//!
//! Makes 2 displays. No pointer or keyboard input. The Qt app comes to the
//! front for a moment as it starts, so keep your hands off. The first run downloads `PySide6` into target/e2e/qtenv.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    McpClient, Rect, allow_on_your_screen, bounds_of, check, json, kill_ours, our_binary, out,
    pid_of, qt_list_app, run_e2e_en, skip, sleep_ms, windows_of,
};
use anyhow::{Context, Result};
use serde_json::Value;

/// Longer than ADR 0007's 3 s after an action, so each pop-up opens with
/// neither display being driven.
const REOPEN_MS: u64 = 4000;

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
        "Qt shows its first window where it likes until Agent Screen moves it, as in viewerqt",
    );
    let state = out().join("popupanchor.json");
    let log = out().join("popupanchor.log");
    fs_err::remove_file(&state).ok();
    fs_err::remove_file(&log).ok();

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
    let launched = client.call(
        "launch_app",
        json!({
            "display_id": first,
            "app": app,
            "environment": {
                "QTLIST_STATE": state,
                "QTLIST_LOG": log,
                "QTLIST_REOPEN_MS": REOPEN_MS.to_string(),
            },
        }),
    )?;
    let started = Instant::now();
    let window = launched
        .window()
        .context("launch_app gave no window")?
        .window_id;
    let list = List {
        pid: pid_of(&our_binary("QtList").to_string_lossy()).context("no QtList running")?,
        window,
        state,
    };

    list.check_popups("on the display the app started on", first, 1)?;
    let moved = client.call(
        "place_window",
        json!({ "display_id": second, "window_id": window }),
    )?;
    check(
        "place_window moves the window to the second display",
        moved.get("moved_from") == &json!(first),
        moved.text(),
    );
    list.check_popups("on the display the window moved to", second, 2)?;
    check(
        "both displays were checked inside the app's 30 s cold start",
        started.elapsed() < Duration::from_secs(30),
        format!("{:?}", started.elapsed()),
    );
    client.close();
    Ok(())
}

struct List {
    pid: u32,
    window: u64,
    state: std::path::PathBuf,
}

impl List {
    fn state(&self) -> Value {
        fs_err::read_to_string(&self.state)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    /// The app's window and its results' window, as the window list has
    /// them: Qt's own global frames go stale once its window is moved.
    fn frames(&self) -> Option<(Rect, Rect)> {
        let shown = windows_of(self.pid);
        let main = shown.iter().find(|w| w.id == self.window)?;
        let popup = shown
            .iter()
            .find(|w| w.id != self.window && w.layer == POPUP_LAYER)?;
        let rect = |w: &agent_screen_tests::Frame| [w.x, w.y, w.width, w.height];
        Some((rect(main), rect(popup)))
    }

    /// The next `count` pop-ups that open each stay under the search box,
    /// and so on `display`.
    fn check_popups(&self, place: &str, display: u64, count: u32) -> Result<()> {
        let [x, y, w, h] = bounds_of(display)?;
        // One already up may have opened before the window came here.
        let past = Instant::now();
        while self.frames().is_some() && past.elapsed() < Duration::from_secs(8) {
            sleep_ms(50);
        }
        for round in 1..=count {
            let waiting = Instant::now();
            while self.frames().is_none() && waiting.elapsed() < Duration::from_secs(10) {
                sleep_ms(20);
            }
            // Past the longest wait of a catch, and Qt's own late move.
            sleep_ms(600);
            let state = self.state();
            let seen = self.frames();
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
                &format!("pop-up {round} {place} stays under its field"),
                anchored,
                format!(
                    "display {:?}, window and pop-up {seen:?}, Qt {state}",
                    [x, y, w, h]
                ),
            );
            let open = Instant::now();
            while self.frames().is_some() && open.elapsed() < Duration::from_secs(8) {
                sleep_ms(50);
            }
        }
        Ok(())
    }
}
