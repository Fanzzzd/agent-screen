//! A real click in the Viewer on a chat list row selects the row. The user
//! clicked chats in WeCom's list through the Viewer: the row flashed and the
//! chat stayed, 15 of 15 times. WeCom's sidebar moves the selection on the
//! mouse up only when `+[NSEvent mouseLocation]`, the pointer itself, is in
//! the row, and a synthetic Viewer click leaves the pointer on the user's
//! screen. With Viewer Passthrough (ADR 0029) the pointer is on the display
//! at the matching point, and the click is native HID input there.
//! tools/chatlist.swift reads the pointer the same way. The script checks
//! the effect, the selection, not that a press arrived.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e viewerchatlist
//!
//! `AGENTSCREEN_NO_PASSTHROUGH=1` turns Passthrough off in the test app, to
//! see the clicks fail as they did. Makes 2 displays: the stage and the
//! list's. A sign on your screen counts down from 3 and says when you have
//! the machine back. The pointer goes back where it was.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Rect, chat_list_app, check, e2e_println, hid, json, kill_ours, on_screen,
    open_user_stage, our_binary, out, run_e2e, sign_step, sleep_ms, start_test_app, stop_test_app,
    window_titled,
};
use anyhow::{Context, Result};
use serde_json::Value;

const KEY: &str = "viewerchatlist";
/// The rows the user clicks through the Viewer, in order. The list starts
/// on alice.
const CLICKS: [&str; 3] = ["carol", "dave", "bob"];

fn main() -> ExitCode {
    run_e2e(|| {
        let off = std::env::var("AGENTSCREEN_NO_PASSTHROUGH").unwrap_or_default();
        start_test_app(&[
            ("AGENTSCREEN_LANG", "en"),
            ("AGENTSCREEN_NO_PASSTHROUGH", &off),
        ])?;
        let home = hid(&["at"]).ok();
        let result = test();
        if let Some(home) = home {
            let home: Vec<&str> = home.split_whitespace().collect();
            if let [x, y] = home[..] {
                hid(&["warp", x, y]).ok();
            }
        }
        kill_ours(our_binary("ChatList"));
        stop_test_app();
        result
    })
}

struct List {
    control: Control,
    id: u64,
    size: (f64, f64),
    state: std::path::PathBuf,
}

impl List {
    fn state(&self) -> Value {
        fs_err::read_to_string(&self.state)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    fn selected(&self) -> String {
        self.state()["selected"].as_str().unwrap_or("?").to_string()
    }

    fn ups(&self) -> usize {
        self.state()["ups"].as_array().map_or(0, Vec::len)
    }

    /// The middle of `row`, in the display's points.
    fn on_display(&self, row: &str) -> Result<(f64, f64)> {
        let window = window_titled(&self.control, KEY, self.id, "chatlist")?;
        let state = self.state();
        let r = &state["rows"][row];
        let f = |i: usize| r[i].as_f64().context("no row frame");
        Ok((
            window["x"].as_f64().context("x")? + f(0)? + f(2)? / 2.0,
            window["y"].as_f64().context("y")? + f(1)? + f(3)? / 2.0,
        ))
    }

    /// The middle of `row` in the Viewer's picture, in global points.
    fn in_viewer(&self, row: &str) -> Result<(f64, f64)> {
        let at = self.on_display(row)?;
        let viewer = self.control.call("debugViewer", json!({}))?;
        let image: Rect = serde_json::from_value(viewer["image"].clone()).context("image")?;
        Ok(on_screen(image, self.size, at.0, at.1))
    }

    /// Wait up to a second for a mouse up past `before`, and a little more
    /// for its selection.
    fn settle(&self, before: usize) {
        for _ in 0..10 {
            if self.ups() > before {
                break;
            }
            sleep_ms(100);
        }
        sleep_ms(200);
    }
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    open_user_stage(&control)?;
    let made = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Viewer chat list", "width": 1280, "height": 600 }),
    )?;
    let id = made["displayId"].as_u64().context("display id")?;
    let size = (
        made["width"].as_f64().unwrap_or(1280.0),
        made["height"].as_f64().unwrap_or(600.0),
    );
    let state = out().join("chatlist.json");
    fs_err::remove_file(&state).ok();
    let app = chat_list_app()?;
    control.call(
        "launchApp",
        json!({
            "sessionKey": KEY,
            "displayId": id,
            "app": app.to_str(),
            "environment": { "CHATLIST_STATE": state.to_str() },
        }),
    )?;
    let list = List {
        control,
        id,
        size,
        state,
    };
    for _ in 0..50 {
        if list.state()["rows"]["dave"].is_array() {
            break;
        }
        sleep_ms(100);
    }
    sleep_ms(500);
    check(
        "the chat list is up on the display",
        list.state()["rows"]["dave"].is_array()
            && window_titled(&list.control, KEY, id, "chatlist").is_ok(),
        list.state().to_string(),
    );
    let result = cases(&list);
    e2e_println!("the chat list's mouse ups: {}", list.state()["ups"]);
    list.control
        .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))?;
    result
}

fn cases(list: &List) -> Result<()> {
    let rows = list.state()["rows"].clone();
    let ys = ["alice", "bob", "carol", "dave"].map(|name| rows[name][1].as_f64());
    check(
        "the fixture reports the rows from the top of the window down",
        ys.iter().all(Option::is_some) && ys.windows(2).all(|pair| pair[0] < pair[1]),
        rows.to_string(),
    );
    // An agent's click, sent in the background with the pointer elsewhere:
    // the row reads the pointer and stays unselected. Printed, not
    // checked: an agent's click on such a row is `real_input`'s job
    // (ADR 0013, Clicks).
    let at = list.on_display("dave")?;
    let before = list.ups();
    list.control.call(
        "click",
        json!({ "sessionKey": KEY, "displayId": list.id, "x": at.0, "y": at.1 }),
    )?;
    list.settle(before);
    e2e_println!(
        "note: an agent's background click on dave: selected {}",
        list.selected()
    );

    list.control.call(
        "debugShow",
        json!({ "surface": "viewer", "displayId": list.id }),
    )?;
    sleep_ms(1200);
    let pt = list.control.call("debugPassthrough", json!({}))?;
    check(
        "Viewer Passthrough is on, with its tap",
        pt["enabled"] == true && pt["tap"] == true,
        pt.to_string(),
    );
    // Both taps at the head of the HID chain: Passthrough's registered
    // last, so it sees each press before the private press can take it.
    check(
        "Passthrough's tap runs before the private press's",
        pt["aheadOfPrivatePress"] == true,
        format!("taps registered in order {}", pt["taps"]),
    );

    sign_step("clicks on three rows of the chat list / 点聊天列表的三行");
    for (i, row) in CLICKS.into_iter().enumerate() {
        let at = list.in_viewer(row)?;
        if i > 0 {
            // Off the picture first, so each click comes from the user's
            // screen as the first did: the leave and the hover that enters
            // run every time.
            let viewer = list.control.call("debugViewer", json!({}))?;
            let image: Rect = serde_json::from_value(viewer["image"].clone()).context("image")?;
            let off = (image[0] - 30.0, image[1] + image[3] / 2.0);
            hid(&["warp", &off.0.to_string(), &off.1.to_string()])?;
            sleep_ms(200);
        }
        let before = list.ups();
        // The pointer rests on the row until the app has the up, as a hand
        // does after a click: `hid click` alone moves it back 200 ms after
        // the up, and an app that handles the up later reads it elsewhere.
        hid(&["click", &at.0.to_string(), &at.1.to_string(), "--stay"])?;
        list.settle(before);
        let state = list.state();
        let up = state["ups"].as_array().and_then(|u| u.last()).cloned();
        let selected = list.selected();
        check(
            &format!("a real click in the Viewer on {row} selects it"),
            selected == row,
            format!("selected {selected}, last up {up:?}"),
        );
        check(
            &format!("at the mouse up on {row}, the pointer itself is in the row"),
            up.as_ref()
                .is_some_and(|u| u["row"] == row && u["pointerInside"] == true),
            format!("{up:?}"),
        );
        // The first press starts the Takeover of the live display; after
        // it, hover enters a display the user has.
        let by = if i == 0 { "press" } else { "hover" };
        let pt = list.control.call("debugPassthrough", json!({}))?;
        check(
            &format!("the click on {row} went through Passthrough, entered by {by}"),
            pt["state"] == "on" && pt["lastEnter"]["by"] == by,
            format!("{} by {}", pt["state"], pt["lastEnter"]),
        );
    }
    let pt = list.control.call("debugPassthrough", json!({}))?;
    check(
        "the first press entered and took the display over",
        pt["holder"] == "Takeover",
        pt["holder"].to_string(),
    );
    Ok(())
}
