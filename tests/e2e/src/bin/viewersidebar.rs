//! A real click in the Viewer on a sidebar tab switches the page. The user
//! clicked WeCom's Messages, Calendar and Contacts through the Viewer: each
//! tab lit up for a moment and the page stayed. WeCom 5.0.13 acts on the
//! mouse up, and where it reads the pointer itself, a click Agent Screen
//! posts in the background never counts. tools/sidebar.swift has one tab
//! for each way AppKit code takes a click, WeCom's two among them, and the
//! script asserts the effect, the page, not that a press was delivered.
//!
//! For each tab:
//! - an agent's click, sent in the background. The two tabs that ask where
//!   the pointer is take that only as `real_input` (ADR 0013, Clicks), so
//!   what they do is printed, not checked;
//! - a real click in the Viewer while the user's own app is in front;
//! - a real click in the Viewer while the Viewer is in front.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e viewersidebar
//!
//! Makes 2 displays: the stage and the sidebar's. A sign on your screen
//! counts down from 3 and says when you have the machine back. Your app is
//! in front again when the run ends.

use std::process::{Command, ExitCode};

use agent_screen_tests::{
    Control, Rect, check, hid, instance, json, kill_ours, on_screen, open_user_stage, our_binary,
    out, run, sh_lenient, sidebar_app, sign_step, sleep_ms, start_test_app, stop_test_app,
    window_titled,
};
use anyhow::{Context, Result};
use serde_json::Value;

const KEY: &str = "viewersidebar";
const TABS: [&str; 5] = ["event", "pointer", "table", "button", "hover"];
/// The tabs that act only when the pointer itself is over them.
const POINTER_READERS: [&str; 2] = ["pointer", "hover"];

fn main() -> ExitCode {
    if instance().is_none() {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        // Before the sign shows: its window can be the front one after.
        let users = frontmost("bundleid");
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(users);
        kill_ours(our_binary("Sidebar"));
        stop_test_app();
        result
    })
}

struct Sidebar {
    control: Control,
    id: u64,
    size: (f64, f64),
    state: std::path::PathBuf,
    log: std::path::PathBuf,
    /// The bundle id of the user's front app when the run began.
    users: String,
}

impl Sidebar {
    fn state(&self) -> Value {
        std::fs::read_to_string(&self.state)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    fn count(&self, tab: &str) -> u64 {
        self.state()["counts"][tab].as_u64().unwrap_or(0)
    }

    /// The middle of `tab`, from the window's top-left corner.
    fn in_window(&self, tab: &str) -> Result<(f64, f64)> {
        let row = &self.state()["rows"][tab];
        let f = |i: usize| row[i].as_f64();
        Ok((
            f(0).context("no row")? + f(2).context("no row")? / 2.0,
            f(1).context("no row")? + f(3).context("no row")? / 2.0,
        ))
    }

    /// The middle of `tab`, in the display's points.
    fn on_display(&self, tab: &str) -> Result<(f64, f64)> {
        let window = window_titled(&self.control, KEY, self.id, "sidebar")?;
        let at = self.in_window(tab)?;
        Ok((
            window["x"].as_f64().context("x")? + at.0,
            window["y"].as_f64().context("y")? + at.1,
        ))
    }

    /// The middle of `tab` in the Viewer's picture, in global points.
    fn in_viewer(&self, tab: &str) -> Result<(f64, f64)> {
        let at = self.on_display(tab)?;
        let viewer = self.control.call("debugViewer", json!({}))?;
        let image: Rect = serde_json::from_value(viewer["image"].clone()).context("image")?;
        Ok(on_screen(image, self.size, at.0, at.1))
    }

    fn mark(&self, case: &str) {
        let _ = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.log)
            .and_then(|mut f| {
                std::io::Write::write_all(&mut f, format!("--- {case}\n").as_bytes())
            });
    }

    /// Whether `tab` acted since `before`, within a second, and the page.
    fn acted(&self, tab: &str, before: u64) -> (bool, String) {
        for _ in 0..10 {
            if self.count(tab) > before {
                break;
            }
            sleep_ms(100);
        }
        // An up that comes late still shows in the log.
        sleep_ms(200);
        (
            self.count(tab) > before,
            self.state()["page"].as_str().unwrap_or("?").to_string(),
        )
    }

    fn users_app_in_front(&self) {
        if !self.users.is_empty() {
            bring_to_front(&["-b", &self.users], &self.users, 200);
        }
    }
}

fn bring_to_front(target: &[&str], bundle: &str, settle: u64) {
    let _ = Command::new("/usr/bin/open").args(target).status();
    for _ in 0..20 {
        if frontmost("bundleid") == bundle {
            break;
        }
        sleep_ms(100);
    }
    sleep_ms(settle);
}

/// The front app's `field`, `bundleid` or `name`, as `lsappinfo` says.
fn frontmost(field: &str) -> String {
    let front = sh_lenient("/usr/bin/lsappinfo", &["front"]);
    sh_lenient(
        "/usr/bin/lsappinfo",
        &["info", "-only", field, front.trim()],
    )
    .rsplit('=')
    .next()
    .unwrap_or_default()
    .trim()
    .trim_matches('"')
    .to_string()
}

fn test(users: String) -> Result<()> {
    let control = Control::connect()?;
    open_user_stage(&control)?;
    let made = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Viewer sidebar", "width": 1280, "height": 600 }),
    )?;
    let id = made["displayId"].as_u64().context("display id")?;
    let size = (
        made["width"].as_f64().unwrap_or(1280.0),
        made["height"].as_f64().unwrap_or(600.0),
    );
    let (state, log) = (out().join("sidebar.json"), out().join("sidebar.log"));
    let _ = std::fs::remove_file(&state);
    let _ = std::fs::remove_file(&log);
    let app = sidebar_app()?;
    control.call(
        "launchApp",
        json!({
            "sessionKey": KEY,
            "displayId": id,
            "app": app.to_str(),
            "environment": {
                "SIDEBAR_STATE": state.to_str(),
                "SIDEBAR_LOG": log.to_str(),
            },
        }),
    )?;
    let bar = Sidebar {
        control,
        id,
        size,
        state,
        log,
        users,
    };
    for _ in 0..50 {
        if bar.state()["rows"]["hover"].is_array() {
            break;
        }
        sleep_ms(100);
    }
    sleep_ms(500);
    check(
        "the sidebar app is up on the display",
        bar.state()["rows"]["hover"].is_array()
            && window_titled(&bar.control, KEY, id, "sidebar").is_ok(),
        bar.state().to_string(),
    );
    check(
        "the script knows your front app, to bring it back for the first case",
        !bar.users.is_empty(),
        "the front process had no bundle id when the run began",
    );
    let result = cases(&bar);
    println!(
        "the sidebar's log:\n{}",
        std::fs::read_to_string(&bar.log).unwrap_or_default()
    );
    bar.users_app_in_front();
    bar.control
        .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))?;
    result
}

fn cases(bar: &Sidebar) -> Result<()> {
    let id = bar.id;
    // 1. The agent's click, posted in the background, with no Viewer.
    for tab in TABS {
        let at = bar.on_display(tab)?;
        let before = bar.count(tab);
        bar.mark(&format!("agent {tab}"));
        bar.control.call(
            "click",
            json!({ "sessionKey": KEY, "displayId": id, "x": at.0, "y": at.1 }),
        )?;
        let (acted, page) = bar.acted(tab, before);
        // A tab that asks where the pointer is takes an agent's click only
        // as `real_input` (ADR 0013, Clicks): what it does here is printed.
        if POINTER_READERS.contains(&tab) {
            println!("note: an agent's click on the {tab} tab: acted {acted}, page {page}");
            continue;
        }
        check(
            &format!("an agent's click on the {tab} tab switches the page"),
            acted && page == tab,
            format!("acted {acted}, page {page}"),
        );
    }

    bar.control
        .call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(1200);
    let viewer = bar.control.call("debugViewer", json!({}))?;
    check(
        "the tap that keeps Viewer presses from other apps is on",
        viewer["privatePress"] == true,
        viewer["privatePress"].to_string(),
    );

    // 2. The user's click in the Viewer, with their own app in front, as
    // when they turn from their work to the Viewer. 3. The same with the
    // Viewer in front, as for every click after the first.
    for front in ["your app", "the Viewer"] {
        sign_step(&format!(
            "clicks on the sidebar's tabs with {front} in front / 点侧边栏的每个标签"
        ));
        for tab in TABS {
            if front == "your app" {
                bar.users_app_in_front();
            }
            let app = frontmost("name");
            let at = bar.in_viewer(tab)?;
            let before = bar.count(tab);
            bar.mark(&format!("viewer {tab}, {front} in front ({app})"));
            // The pointer stays on the tab until the app has the up, as a
            // hand rests after a click. `hid click` alone puts it back 200
            // ms after the up, a jump no hand makes: an app the click just
            // brought to the front handled its up 200 ms late or more, read
            // +[NSEvent mouseLocation] off the display, and the pointer tab
            // missed it.
            let home = hid(&["at"])?;
            hid(&["click", &at.0.to_string(), &at.1.to_string(), "--stay"])?;
            let (acted, page) = bar.acted(tab, before);
            let home: Vec<&str> = home.split_whitespace().collect();
            if let [x, y] = home[..] {
                hid(&["warp", x, y])?;
            }
            check(
                &format!(
                    "with {front} in front, a real click in the Viewer on the {tab} tab switches the page"
                ),
                acted && page == tab,
                format!("acted {acted}, page {page}, front app before the click {app}"),
            );
        }
    }

    Ok(())
}
