//! A native pop-up button and combo box chosen with `act_on_element`
//! `set_value` while their menus stay closed (#79). The pop-up takes its item's
//! title as type-ahead, sent to the fixture's process only; the combo box
//! takes `AXValue` and `AXConfirm`. The fixture writes what it holds and how
//! often a menu opened into its title: tests/e2e/tools/menuchoice.swift.
//! A title with a space is refused before any key, as a space can open the
//! menu and an AppKit pop-up lists no items to tell whether the part before
//! it is enough. So are a pop-up that takes no focus and a `WebKit` page's
//! select. A wrong-case title, an earlier item that starts with the title,
//! a rejected combo commit and unsafe titles fail and say so; a Takeover
//! during either choice stops it.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e menuchoice
//!
//! 1 display. The fixture exits on its own within 55 s.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Window, check, json, kill_ours, menu_choice_app, our_binary, out, run_e2e, sh,
    sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use regex::Regex;
use serde_json::Value;

const KEY: &str = "menuchoice";

enum Outcome {
    Chosen,
    /// Refused before any key: the pop-up is as it was.
    Refused(&'static str),
    /// Typed, then the check failed and said so.
    Failed(&'static str),
}

fn main() -> ExitCode {
    run_e2e(|| {
        let fixture = menu_choice_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&fixture);
        kill_ours(our_binary("MenuChoice"));
        stop_test_app();
        result
    })
}

#[expect(
    clippy::cognitive_complexity,
    clippy::too_many_lines,
    reason = "one linear scenario"
)]
fn test(fixture: &std::path::Path) -> Result<()> {
    let c = Control::connect()?;
    let display = c.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Menu choice", "width": 1100, "height": 700 }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    let marker = out().join("menuchoice-setter");
    let pane_state = out().join("menuchoice-pane-state");
    fs_err::remove_file(&marker).ok();
    fs_err::remove_file(&pane_state).ok();
    let result = (|| -> Result<()> {
        let launch = c.call(
            "launchApp",
            json!({ "sessionKey": KEY, "displayId": id, "app": fixture, "environment": {
                "MENU_DISPLAY_ID": id.to_string(),
                "MENU_SETTER_MARKER": marker,
                "MENU_PANE_STATE": pane_state,
            } }),
        )?;
        let window = launch["window"]["windowId"]
            .as_u64()
            .context("fixture window")?;
        let call = |method: &str, mut p: Value| {
            p["sessionKey"] = json!(KEY);
            p["displayId"] = json!(id);
            p["windowId"] = json!(window);
            c.call(method, p)
        };
        let title = || -> Result<String> {
            Ok(call("listWindows", json!({}))?["windows"]
                .as_array()
                .and_then(|a| a.iter().find(|w| w["windowId"] == window))
                .and_then(|w| w["title"].as_str())
                .unwrap_or_default()
                .to_owned())
        };
        let element = |role: &str, name: &str| -> Result<u64> {
            let tree = call("windowState", json!({}))?["tree"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let found = Regex::new(&format!(r#"\[(\d+)\] {role} "{name}""#))?
                .captures(&tree)
                .with_context(|| format!("no {name} in {tree}"))?;
            Ok(found[1].parse()?)
        };
        let set = |role: &str, name: &str, value: &str| {
            call(
                "elementAction",
                json!({ "element": element(role, name)?, "action": "set_value", "value": value }),
            )
        };

        for (role, name, value, expected) in [
            ("popupbutton", "Fruit", "Cherry", "fruit=Cherry"),
            ("popupbutton", "Fruit", "Banana", "fruit=Banana"),
            ("combobox", "Color", "Blue", "color=Blue"),
        ] {
            let result = set(role, name, value);
            let mut shown = String::new();
            for _ in 0..20 {
                shown = title()?;
                if shown.contains(expected) {
                    break;
                }
                sleep_ms(50);
            }
            check(
                &format!("{name} chooses {value} without opening a menu"),
                result.is_ok() && shown.contains(expected) && shown.contains("opens=0"),
                format!("{result:?}; {shown}"),
            );
        }

        // A title with a space, which is never typed, a repeated key, CJK,
        // and a title an earlier item starts with.
        for (value, outcome) in [
            ("Dragon fruit", Outcome::Refused("never types one")),
            ("10", Outcome::Chosen),
            ("11", Outcome::Chosen),
            ("1", Outcome::Chosen),
            ("1", Outcome::Chosen),
            ("中文", Outcome::Chosen),
            ("Dragon", Outcome::Failed("can't reach")),
            ("Banana", Outcome::Chosen),
        ] {
            let before = title()?;
            let result = set("popupbutton", "Fruit", value);
            let mut shown = String::new();
            for _ in 0..20 {
                shown = title()?;
                if shown.contains(&format!("fruit={value} ")) {
                    break;
                }
                sleep_ms(50);
            }
            let says = |text: &str| {
                result
                    .as_ref()
                    .err()
                    .is_some_and(|e| format!("{e:#}").contains(text))
            };
            let (label, ok) = match outcome {
                Outcome::Chosen => (
                    "is chosen".to_string(),
                    result.is_ok() && shown.contains(&format!("fruit={value} ")),
                ),
                Outcome::Refused(text) => (
                    format!("is refused before any key, saying {text:?}"),
                    says(text) && says("Nothing was sent") && shown == before,
                ),
                Outcome::Failed(text) => (format!("fails saying {text:?}"), says(text)),
            };
            // The combo box beside it keeps its value.
            check(
                &format!("{value:?} {label}, with no menu opened"),
                ok && shown.contains("opens=0") && shown.contains("color=Blue "),
                format!("{result:?}; {before} -> {shown}"),
            );
        }

        // Keys go out only once the pop-up is the app's focused element.
        let locked = set("popupbutton", "Locked", "Kiwi");
        let shown = title()?;
        check(
            "a pop-up that takes no focus gets no key",
            locked
                .as_ref()
                .err()
                .is_some_and(|e| format!("{e:#}").contains("focused element"))
                && shown.contains("locked=Apple ")
                && shown.contains("opens=0"),
            format!("{locked:?}; {shown}"),
        );
        // The note field takes focus once the pop-up has taken its first
        // key: the rest must not land there, no menu may open, and the
        // call must not succeed.
        let jump = set("popupbutton", "Jump", "Blueberry");
        sleep_ms(300);
        let shown = title()?;
        check(
            "focus moving to a field mid-title stops typing, and the field gets no key",
            jump.as_ref()
                .err()
                .is_some_and(|e| format!("{e:#}").contains("took key focus"))
                && shown.contains("keys=1 note= ")
                && shown.contains("opens=0"),
            format!("{jump:?}; {shown}"),
        );
        // A WebKit page's select may open its menu on a key: none is sent.
        let web = set("popupbutton", "Web fruit", "Kiwi");
        check(
            "a WebKit page's select is refused before any key",
            web.as_ref().err().is_some_and(|e| {
                let e = format!("{e:#}");
                e.contains("in neither") && e.contains("nothing was sent")
            }),
            format!("{web:?}"),
        );

        let wrong_case = set("popupbutton", "Fruit", "banana");
        check(
            "a wrong-case item title fails and names what the pop-up shows",
            wrong_case
                .as_ref()
                .err()
                .is_some_and(|e| format!("{e:#}").contains("shows \"Banana\"")),
            format!("{wrong_case:?}"),
        );
        let commit = set("combobox", "Color", "Reject");
        check(
            "a combo commit the app rejects fails and names the value it restored",
            commit
                .as_ref()
                .err()
                .is_some_and(|e| format!("{e:#}").contains("Blue")),
            format!("{commit:?}"),
        );
        for value in ["Cherry\n", " Banana", "\u{f701}Banana"] {
            let rejected = set("popupbutton", "Fruit", value);
            check(
                &format!("the title {value:?} is refused before any key"),
                rejected
                    .as_ref()
                    .err()
                    .is_some_and(|e| format!("{e:#}").contains("invalid: a pop-up button takes")),
                format!("{rejected:?}"),
            );
        }

        // The fixture's setter writes the marker, then holds AXValue for
        // 0.4 s: the Takeover starts while it runs.
        let pending = c.begin(
            "elementAction",
            json!({ "sessionKey": KEY, "displayId": id, "windowId": window,
                "element": element("combobox", "Color")?, "action": "set_value", "value": "Slow" }),
        )?;
        for _ in 0..100 {
            if marker.exists() {
                break;
            }
            sleep_ms(10);
        }
        anyhow::ensure!(marker.exists(), "the fixture's slow setter never ran");
        call("debugTakeover", json!({ "active": true }))?;
        let during = pending.wait();
        call("debugTakeover", json!({ "active": false }))?;
        let shown = title()?;
        check(
            "a Takeover while AXValue is set stops the combo before AXConfirm",
            during
                .as_ref()
                .err()
                .is_some_and(|e| format!("{e:#}").contains("takeover"))
                && shown.contains("color=Blue"),
            format!("{during:?}; {shown}"),
        );

        // Within the 1.2 s wait for an earlier search to end.
        let pending = c.begin(
            "elementAction",
            json!({ "sessionKey": KEY, "displayId": id, "windowId": window,
                "element": element("popupbutton", "Fruit")?, "action": "set_value", "value": "Cherry" }),
        )?;
        sleep_ms(100);
        call("debugTakeover", json!({ "active": true }))?;
        let interrupted = pending.wait();
        call("debugTakeover", json!({ "active": false }))?;
        let shown = title()?;
        check(
            "a Takeover during pop-up type-ahead stops it before any key",
            interrupted
                .as_ref()
                .err()
                .is_some_and(|e| format!("{e:#}").contains("takeover"))
                && shown.contains("fruit=Banana"),
            format!("{interrupted:?}; {shown}"),
        );

        let menu_bounds = || -> Result<(f64, f64, f64, f64)> {
            for _ in 0..20 {
                let out = sh(
                    "/usr/bin/swift",
                    &[
                        "-e",
                        &format!(
                            "import CoreGraphics
let disp = CGDisplayBounds({id})
let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
for w in list {{
  guard let layer = w[kCGWindowLayer as String] as? Int, layer == 101,
        let b = w[kCGWindowBounds as String] as? [String: Double],
        let x = b[\"X\"], let y = b[\"Y\"], let width = b[\"Width\"], let height = b[\"Height\"] else {{ continue }}
  let r = CGRect(x: x, y: y, width: width, height: height)
  if disp.intersects(r) {{ print(x - disp.origin.x, y - disp.origin.y, width, height); break }}
}}"
                        ),
                    ],
                )?;
                let nums: Vec<f64> = out
                    .split_whitespace()
                    .filter_map(|s| s.parse().ok())
                    .collect();
                if let [mx, my, mw, mh] = nums[..] {
                    return Ok((mx, my, mw, mh));
                }
                sleep_ms(50);
            }
            anyhow::bail!("no layer 101 menu on display {id}");
        };

        // #205 + #207: NSPopUpButton hosted by an out-of-process `.appex`
        // remote view (`MenuPane.appex`) behind an empty host window (`PaneHost`).
        let open_pane = element("button", "Open Pane")?;
        call(
            "elementAction",
            json!({ "element": open_pane, "action": "press" }),
        )?;
        let pane_at = |starts: &str| -> Result<Option<[f64; 2]>> {
            let listed = c.call("listWindows", json!({ "displayId": id }))?;
            let windows: Vec<Window> = serde_json::from_value(listed["windows"].clone())?;
            let window = windows.iter().find(|w| w.title.starts_with(starts));
            Ok(window.map(|w| [w.x, w.y]))
        };
        let mut under_host = false;
        for _ in 0..40 {
            sleep_ms(50);
            let pane = pane_at("pane=")?;
            under_host = pane.is_some() && pane == pane_at("PaneHost")?;
            if under_host {
                break;
            }
        }
        anyhow::ensure!(under_host, "the .appex pane never sat under its host");
        c.call(
            "click",
            json!({ "sessionKey": KEY, "displayId": id, "x": 635, "y": 194 }),
        )
        .ok();
        let mut pane_shown = String::new();
        for _ in 0..20 {
            pane_shown = fs_err::read_to_string(&pane_state).unwrap_or_default();
            if pane_shown.contains("paneMenu=1") {
                break;
            }
            sleep_ms(50);
        }
        if let Ok((mx, my, mw, mh)) = menu_bounds() {
            c.call(
                "click",
                json!({
                    "sessionKey": KEY,
                    "displayId": id,
                    "x": (mx + mw * 0.5).round(),
                    "y": (my + mh * 0.82).round()
                }),
            )
            .ok();
            for _ in 0..20 {
                pane_shown = fs_err::read_to_string(&pane_state).unwrap_or_default();
                if pane_shown.contains("pane=Manually") && pane_shown.contains("paneMenu=0") {
                    break;
                }
                sleep_ms(50);
            }
        }
        check(
            "background click through a host window into an .appex NSMenu item picks Manually (#205, #207)",
            pane_shown.contains("pane=Manually") && pane_shown.contains("paneMenu=0"),
            pane_shown,
        );
        std::process::Command::new("/usr/bin/pkill")
            .args(["-f", "MenuPane.appex/Contents/MacOS/MenuPane"])
            .status()
            .ok();
        sleep_ms(150);

        // #205 + #207: pop-up button inside an NSWindow.beginSheet sheet,
        // closed-menu set_value on the AXSheet, background click on an item of
        // its open NSMenu, and background click outside to cancel the NSMenu.
        let open_sheet = element("button", "Open Sheet")?;
        call(
            "elementAction",
            json!({ "element": open_sheet, "action": "press" }),
        )?;
        let mut sheet_win = None;
        for _ in 0..30 {
            sleep_ms(50);
            sheet_win = call("listWindows", json!({}))?["windows"]
                .as_array()
                .and_then(|a| {
                    a.iter().find_map(|w| {
                        let wid = w["windowId"].as_u64()?;
                        let t = w["title"].as_str().unwrap_or_default();
                        (wid != window && t != "PaneHost" && !t.starts_with("pane=")).then_some(wid)
                    })
                });
            if sheet_win.is_some() {
                break;
            }
        }
        let sheet_id = sheet_win.context("sheet window id in listWindows")?;
        let sheet_call = |method: &str, mut p: Value| {
            p["sessionKey"] = json!(KEY);
            p["displayId"] = json!(id);
            p["windowId"] = json!(sheet_id);
            c.call(method, p)
        };
        let sheet_element = |role: &str, name: &str| -> Result<u64> {
            let tree = sheet_call("windowState", json!({}))?["tree"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let found = Regex::new(&format!(r#"\[(\d+)\] {role} "{name}""#))?
                .captures(&tree)
                .with_context(|| format!("no {name} in sheet {tree}"))?;
            Ok(found[1].parse()?)
        };
        for (value, expected) in [("Daily", "sheet=Daily "), ("Weekly", "sheet=Weekly ")] {
            let freq = sheet_element("popupbutton", "Frequency")?;
            let res = sheet_call(
                "elementAction",
                json!({ "element": freq, "action": "set_value", "value": value }),
            );
            let mut shown = String::new();
            for _ in 0..20 {
                shown = title()?;
                if shown.contains(expected) {
                    break;
                }
                sleep_ms(50);
            }
            check(
                &format!("sheet pop-up Frequency chooses {value} without opening a menu (#205)"),
                res.is_ok() && shown.contains(expected) && shown.contains("sheetOpens=0"),
                format!("{res:?}; {shown}"),
            );
        }

        // Open Frequency's NSMenu (#207) and click "Manually" inside it.
        let freq = sheet_element("popupbutton", "Frequency")?;
        sheet_call(
            "elementAction",
            json!({ "element": freq, "action": "press" }),
        )
        .ok();
        for _ in 0..20 {
            if title()?.contains("sheetMenu=1") {
                break;
            }
            sleep_ms(50);
        }
        let mut shown = title()?;
        if let Ok((mx, my, mw, mh)) = menu_bounds() {
            c.call(
                "click",
                json!({
                    "sessionKey": KEY,
                    "displayId": id,
                    "x": (mx + mw * 0.5).round(),
                    "y": (my + mh * 0.82).round()
                }),
            )
            .ok();
            for _ in 0..20 {
                shown = title()?;
                if shown.contains("sheet=Manually ") && shown.contains("sheetMenu=0") {
                    break;
                }
                sleep_ms(50);
            }
        }
        check(
            "background click on an open sheet NSMenu item picks Manually and closes the menu (#207)",
            shown.contains("sheet=Manually ") && shown.contains("sheetMenu=0"),
            shown,
        );

        // Open Frequency's NSMenu again and click outside on the host window to dismiss it (#207).
        let freq = sheet_element("popupbutton", "Frequency")?;
        sheet_call(
            "elementAction",
            json!({ "element": freq, "action": "press" }),
        )
        .ok();
        for _ in 0..20 {
            if title()?.contains("sheetMenu=1") {
                break;
            }
            sleep_ms(50);
        }
        let mut shown = title()?;
        if menu_bounds().is_ok() {
            c.call(
                "click",
                json!({
                    "sessionKey": KEY,
                    "displayId": id,
                    "x": 70,
                    "y": 500
                }),
            )
            .ok();
            for _ in 0..20 {
                shown = title()?;
                if shown.contains("sheetMenu=0") {
                    break;
                }
                sleep_ms(50);
            }
        }
        check(
            "background click outside an open NSMenu dismisses it via AXCancel (#207)",
            shown.contains("sheetMenu=0") && shown.contains("sheet=Manually "),
            shown,
        );
        if let Ok(done) = sheet_element("button", "Done") {
            sheet_call(
                "elementAction",
                json!({ "element": done, "action": "press" }),
            )
            .ok();
        }
        Ok(())
    })();
    // The fixture's window goes before its display does, so macOS can't
    // move it onto the user's screen.
    std::process::Command::new("/usr/bin/pkill")
        .args(["-f", "MenuPane.appex/Contents/MacOS/MenuPane"])
        .status()
        .ok();
    kill_ours(our_binary("MenuChoice"));
    sleep_ms(500);
    c.call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
        .ok();
    result
}
