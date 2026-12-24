//! `act_on_element` press on an Electron app's menu item (issue #39). The
//! fixture's Go > Previous view has no shortcut and writes
//! `event.triggeredByAccelerator` from its click handler. AppKit runs an
//! accessibility press with no current event, and Electron reads anything
//! but a mouse event as a shortcut, which apps drop while a text field has
//! focus.
//!
//! With no field focused, the press goes through accessibility, arrives
//! as a shortcut, asks nothing and says so in a note. With the page's
//! field focused after typing in it, the press asks for the user's pointer
//! (ADR 0013, "Menu items of Electron apps"); allowed, as the card's Allow
//! Queue does, a real click on the Agent Display's menu bar and on the
//! item chooses it once, as a click. The field keeps its text and its
//! focus, the page sees no click or key, no menu stays open, and the
//! pointer and your front app come back. Declined, nothing is chosen.
//! File > Open Recent > notes.txt, one submenu down, allowed, is chosen
//! the same way: the loan crosses into the submenu and clicks the item.
//! With `real_input` false, the press goes through accessibility again.
//! An app that rebuilds its menus as it takes focus, at once or 300 ms
//! later, still gets the click on the item that was listed. An item it
//! enables only in front is chosen, and one it removes or disables is
//! refused with its menu closed. A menu already open stays open.
//!
//! Needs an Electron.app: `target/e2e/Electron.app`, or `E2E_ELECTRON`.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e menupress
//!
//! Makes 1 display. Moves your pointer for a second: keep your hands off
//! the mouse and keyboard while the sign says so.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, allow_on_your_screen, check, cursor, e2e_main, e2e_println, fixture, json, out, probe,
    require_electron, run, sleep_ms, start_test_app, stop_test_app, tool,
};
use anyhow::{Context, Result};
use regex::Regex;
use serde_json::Value;

const KEY: &str = "menupress";

const PREVIOUS: (&str, &str) = ("Go", "Previous view");
const RECENT: (&str, &str) = ("File", "notes.txt");

fn main() -> ExitCode {
    e2e_main(|| {
        let electron = require_electron();
        run(|| {
            allow_on_your_screen(
                "Electron",
                800,
                "Electron brings itself to the front as its first window shows and answers no accessibility call for about 0.5 s after, so nothing can move the window sooner (as in `electron`)",
            );
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            let mut pid = None;
            let result = test(&electron, &mut pid);
            end(&mut pid);
            stop_test_app();
            result
        })
    })
}

/// End only the instance this script started: another script's may run.
fn end(pid: &mut Option<i64>) {
    if let Some(pid) = pid.take() {
        std::process::Command::new("/bin/kill")
            .arg(pid.to_string())
            .status()
            .ok();
    }
}

/// An element's number in a window state's tree.
fn number(tree: &str, pattern: &str) -> Result<i64> {
    let found = Regex::new(&format!(r"\[(\d+)\] {pattern}"))?
        .captures(tree)
        .with_context(|| format!("nothing matches {pattern} in\n{tree}"))?;
    Ok(found[1].parse()?)
}

/// A count the page writes into its title, as `down=2`.
fn seen(title: &str, key: &str) -> String {
    title
        .split_whitespace()
        .find_map(|part| part.strip_prefix(&format!("{key}=")))
        .unwrap_or("0")
        .to_string()
}

fn lines(log: &std::path::Path) -> Vec<String> {
    fs_err::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

/// Lines the log gained after `before`, once it has kept still for `quiet`
/// ms, waiting at most 3 s for the first.
fn new_lines(log: &std::path::Path, before: usize, quiet: u64) -> Vec<String> {
    for _ in 0..30 {
        if lines(log).len() > before {
            break;
        }
        sleep_ms(100);
    }
    sleep_ms(quiet);
    lines(log).split_off(before.min(lines(log).len()))
}

fn test(electron: &std::path::Path, pid: &mut Option<i64>) -> Result<()> {
    let control = Control::connect()?;
    let log = out().join("menupress.log");
    fs_err::remove_file(&log).ok();
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Menu press", "width": 1100, "height": 700 }),
    )?;
    let id = display["displayId"].clone();
    let result = cases(&control, electron, &id, &log, pid).and_then(|()| {
        for ms in ["0", "300"] {
            end(pid);
            let environment = [("HARNESS_MENU_REBUILD", ms)];
            let harness = Harness::launch(&control, electron, &id, &log, &environment, pid)?;
            rebuild_cases(&harness, &log, ms)?;
        }
        Ok(())
    });
    control
        .call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": id, "action": "done" }),
        )
        .ok();
    control
        .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
        .ok();
    result
}

/// The Electron fixture's window on the display.
struct Harness<'a> {
    control: &'a Control,
    id: &'a Value,
    app: String,
    window: Value,
}

impl<'a> Harness<'a> {
    /// `pid` is set as soon as the app runs, for the caller to end it.
    fn launch(
        control: &'a Control,
        electron: &std::path::Path,
        id: &'a Value,
        log: &std::path::Path,
        environment: &[(&str, &str)],
        pid: &mut Option<i64>,
    ) -> Result<Self> {
        let mut env = json!({ "HARNESS_MENU_LOG": log.to_str() });
        for (name, value) in environment {
            env[*name] = json!(value);
        }
        let launched = control.call(
            "launchApp",
            json!({
                "sessionKey": KEY,
                "displayId": id,
                "app": electron.to_str(),
                "arguments": [fixture("electron").to_str()],
                "environment": env,
            }),
        )?;
        *pid = launched["pid"].as_i64();
        Ok(Self {
            control,
            id,
            app: pid.context("no pid")?.to_string(),
            window: launched["window"]["windowId"].clone(),
        })
    }

    fn at(&self, mut params: Value) -> Value {
        params["sessionKey"] = json!(KEY);
        params["displayId"] = self.id.clone();
        params["windowId"] = self.window.clone();
        params
    }

    fn state(&self) -> Result<String> {
        Ok(
            self.control.call("windowState", self.at(json!({})))?["tree"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        )
    }

    fn status(&self) -> Result<Value> {
        self.control.call(
            "inputQueue",
            json!({ "sessionKey": KEY, "displayId": self.id, "action": "status" }),
        )
    }

    /// A menu's items, read from its menu bar title as an agent would; a
    /// submenu's items are in the same list, indented.
    fn menu(&self, title: &str) -> Result<String> {
        let bar = number(&self.state()?, &format!(r#"menubaritem "{title}""#))?;
        let menu = self.control.call(
            "elementAction",
            self.at(json!({ "element": bar, "action": "press" })),
        )?;
        Ok(menu["menu"].as_str().unwrap_or_default().to_string())
    }

    fn item(&self, (title, name): (&str, &str)) -> Result<i64> {
        number(&self.menu(title)?, &format!(r#"menuitem "{name}""#))
    }

    /// A press the user answers from the card while the call waits.
    fn answered(
        &self,
        surface: &str,
        which: (&str, &str),
        real_input: Option<bool>,
    ) -> Result<Result<Value>> {
        let mut params = self.at(json!({ "element": self.item(which)?, "action": "press" }));
        if let Some(real) = real_input {
            params["realInput"] = json!(real);
        }
        let call = self.control.begin("elementAction", params)?;
        sleep_ms(800);
        let asked = self.status()?;
        self.control.call(
            "debugShow",
            json!({ "sessionKey": KEY, "surface": surface, "displayId": self.id }),
        )?;
        let reply = call.wait();
        e2e_println!("asked: {asked}");
        Ok(reply)
    }

    /// Wait until the approval ended and the app has its background menus.
    fn settle(&self) -> Result<()> {
        for _ in 0..50 {
            if self.status()?["grantActive"] == false
                && self
                    .menu("Go")
                    // The app can swap its menus between the read and the press.
                    .is_ok_and(|menu| menu.contains(r#""Background only""#))
            {
                return Ok(());
            }
            sleep_ms(100);
        }
        anyhow::bail!("the app kept its front menus: {}", self.menu("Go")?)
    }
}

/// An app that swaps its menus `ms` after its window takes focus, as Figma
/// does: every item is listed from the background menus and chosen from the
/// ones the loan finds.
fn rebuild_cases(harness: &Harness<'_>, log: &std::path::Path, ms: &str) -> Result<()> {
    let real = |name: &str| -> Result<(Result<Value>, Vec<String>)> {
        harness.settle()?;
        let before = lines(log).len();
        let reply = harness.answered("input-queue-allow", ("Go", name), Some(true))?;
        Ok((reply, new_lines(log, before, 500)))
    };
    let closed = || -> Result<bool> { Ok(probe(&["openmenus", &harness.app])?.trim().is_empty()) };

    // The launch leaves the window focused, and with it the front menus:
    // the end of a loan takes the focus. The menus may swap before the
    // click, which is then refused.
    let primed = harness.answered("input-queue-allow", PREVIOUS, Some(true))?;
    e2e_println!("primed: {primed:?}");
    let (reply, got) = real("Previous view")?;
    check(
        &format!(
            "menus rebuilt {ms} ms after focus: an item that moved is chosen once, as a click"
        ),
        reply.as_ref().is_ok_and(|r| r["route"] == "real_input")
            && got == ["previous accelerator=false"],
        format!("{got:?} {reply:?}"),
    );
    // Later than the click, the swap may find the old menu open.
    if ms != "0" {
        return Ok(());
    }

    let (reply, got) = real("Late enabled")?;
    check(
        "an item listed as disabled runs with real_input true when the open menu enables it",
        reply.is_ok() && got == ["late accelerator=false"],
        format!("{got:?} {reply:?}"),
    );
    for (name, why) in [
        ("Early enabled", "the menu item is disabled"),
        ("Background only", "no longer in the app's menu bar"),
    ] {
        let (reply, got) = real(name)?;
        check(
            &format!("{name}, which the app in front can't run, is refused, and its menu closes"),
            got.is_empty()
                && reply.as_ref().is_err_and(|e| e.to_string().contains(why))
                && closed()?,
            format!("{got:?} {reply:?}"),
        );
    }

    harness.settle()?;
    harness
        .control
        .call("debugMenuWait", json!({ "ms": 5000 }))?;
    let opener = std::process::Command::new(tool("probe")?)
        .args([
            "openmenu",
            &harness.app,
            "Go",
            &harness.id.to_string(),
            "20",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let (reply, got) = real("Previous view")?;
    let opened = opener.wait_with_output()?;
    check(
        "a menu already open on the display stays open, never closed and opened again, until the click on its item",
        opened.status.success() && reply.is_ok() && got == ["previous accelerator=false"],
        format!(
            "{got:?} {reply:?} probe: {}",
            String::from_utf8_lossy(&opened.stdout)
        ),
    );
    Ok(())
}

#[expect(clippy::too_many_lines, reason = "one linear scenario")]
fn cases(
    control: &Control,
    electron: &std::path::Path,
    id: &Value,
    log: &std::path::Path,
    pid: &mut Option<i64>,
) -> Result<()> {
    let harness = Harness::launch(control, electron, id, log, &[], pid)?;
    let app = harness.app.clone();
    let window = harness.window.clone();
    let at = |params: Value| harness.at(params);
    let state = || harness.state();
    let status = || harness.status();
    let title = || -> Result<String> {
        let list = control.call("listWindows", json!({ "sessionKey": KEY, "displayId": id }))?;
        Ok(list["windows"]
            .as_array()
            .and_then(|w| w.iter().find(|w| w["windowId"] == window))
            .and_then(|w| w["title"].as_str())
            .unwrap_or_default()
            .to_string())
    };
    let press = |real_input: Option<bool>| -> Result<Result<Value>> {
        let element = harness.item(PREVIOUS)?;
        let mut params = at(json!({ "element": element, "action": "press" }));
        if let Some(real) = real_input {
            params["realInput"] = json!(real);
        }
        Ok(control.call("elementAction", params))
    };
    let answered = |surface, which| harness.answered(surface, which, None);

    // (1) Nothing focused: accessibility, a shortcut, no request.
    let before = lines(log).len();
    let reply = press(None)?;
    let got = new_lines(log, before, 300);
    let queued = status()?;
    check(
        "with no field focused, the press goes through accessibility as Electron's shortcut and says so",
        got == ["previous accelerator=true"]
            && reply.as_ref().is_ok_and(|r| {
                r["route"].is_null()
                    && r["note"]
                        .as_str()
                        .is_some_and(|n| n.contains("triggeredByAccelerator"))
            }),
        format!("{got:?} {reply:?}"),
    );
    check(
        "a press in the background asks for nothing",
        queued["requests"].as_array().is_some_and(Vec::is_empty) && queued["grantActive"] == false,
        queued.to_string(),
    );

    // Focus the field and type in it, as a person filling a form.
    let field = number(&state()?, "textfield")?;
    control.call(
        "elementAction",
        at(json!({ "element": field, "action": "focus" })),
    )?;
    control.call(
        "type",
        json!({ "sessionKey": KEY, "displayId": id, "text": "abc" }),
    )?;
    sleep_ms(400);
    let page = title()?;
    let front = probe(&["frontpid"])?;
    let pointer = cursor();

    // (2) Focused: the press asks for the pointer; allowed, it runs.
    let before = lines(log).len();
    let reply = answered("input-queue-allow", PREVIOUS)?;
    check(
        "with the field focused, the press waits for the user and, allowed, chooses the item with a real click",
        reply.as_ref().is_ok_and(|r| r["route"] == "real_input"),
        format!("{reply:?}"),
    );
    // (3) Once, as a click.
    let got = new_lines(log, before, 1500);
    check(
        "the item runs once, as a click: Electron says it wasn't a shortcut",
        got == ["previous accelerator=false"],
        format!("{got:?}"),
    );
    // (5) The approval ends by itself, and puts everything back.
    let put_back = |what: &str| -> Result<()> {
        let mut queue = status()?;
        for _ in 0..30 {
            if queue["grantActive"] == false {
                break;
            }
            sleep_ms(100);
            queue = status()?;
        }
        sleep_ms(500);
        let open = probe(&["openmenus", &app])?;
        let front_after = probe(&["frontpid"])?;
        let back = cursor();
        check(
            &format!(
                "after {what}, no menu is open, the approval has ended, and your front app and pointer are back"
            ),
            open.trim().is_empty()
                && queue["grantActive"] == false
                && front_after == front
                && (back.x - pointer.x).abs() < 1.5
                && (back.y - pointer.y).abs() < 1.5,
            format!(
                "open menus {open:?}, {queue}, front {front:?} -> {front_after:?}, pointer {pointer:?} -> {back:?}"
            ),
        );
        // (4) The field keeps its text and focus.
        let tree = state()?;
        check(
            &format!("after {what}, the field kept what was typed, and its focus"),
            tree.contains(r#"textfield value="abc" focused"#),
            tree.lines()
                .find(|l| l.contains("textfield"))
                .unwrap_or_default(),
        );
        // (6) No click or key reached the page.
        let now = title()?;
        check(
            &format!("after {what}, the page saw no click and no key from the menu choice"),
            ["down", "up", "click", "keys", "typed"]
                .iter()
                .all(|k| seen(&now, k) == seen(&page, k)),
            format!("{page:?} -> {now:?}"),
        );
        Ok(())
    };
    put_back("the click")?;

    // (9) An item one submenu down: the loan opens File, crosses into
    // Open Recent's submenu and clicks notes.txt there, once, as a click.
    let before = lines(log).len();
    let reply = answered("input-queue-allow", RECENT)?;
    check(
        "an item in a submenu, allowed, is chosen with a real click too",
        reply.as_ref().is_ok_and(|r| r["route"] == "real_input"),
        format!("{reply:?}"),
    );
    let got = new_lines(log, before, 1500);
    check(
        "the submenu's item runs once, as a click: Electron says it wasn't a shortcut",
        got == ["recent accelerator=false"],
        format!("{got:?}"),
    );
    put_back("the submenu click")?;

    // (7) Declined: nothing runs, not even the shortcut.
    let before = lines(log).len();
    let reply = answered("input-queue-decline", PREVIOUS)?;
    let got = new_lines(log, before, 1500);
    check(
        "declined, the press reports input_pending and chooses nothing",
        got.is_empty()
            && reply
                .as_ref()
                .is_err_and(|e| e.to_string().contains("input_pending")),
        format!("{got:?} {reply:?}"),
    );

    // (8) real_input false: accessibility, as a shortcut, with the note.
    let before = lines(log).len();
    let reply = press(Some(false))?;
    let got = new_lines(log, before, 300);
    check(
        "with real_input false, the press goes through accessibility as the shortcut and says so",
        got == ["previous accelerator=true"]
            && reply.as_ref().is_ok_and(|r| {
                r["route"].is_null() && r["note"].as_str().is_some_and(|n| n.contains("real_input"))
            }),
        format!("{got:?} {reply:?}"),
    );
    Ok(())
}
