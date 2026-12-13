//! Two agent sessions, each with its own window of one app, take turns
//! sending it input (the App Turn, ADR 0030). The app has one key window,
//! so before the turn a second session's click moved the key focus in the
//! middle of the first session's typing, and the rest of its text landed
//! in the other window.
//!
//! The Electron harness stands in for WeCom's chat windows. Session A and
//! session B each have a display. A's `launch_app` starts the harness with
//! its window there; B's `launch_app` asks the running harness for a new
//! window, which its File > New Window opens on B's display.
//!
//! - A types 3000 characters into its window's field while B types 200
//!   into its own. Each field holds exactly its own text;
//! - B's call waited and then typed, or failed with `app_busy` naming A
//!   and sent nothing;
//! - B's `launch_app` for a third window during A's next long `type`: A's
//!   text is complete.
//!
//! Needs an Electron.app: `target/e2e/Electron.app`, or `E2E_ELECTRON`.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e appturn
//!
//! Background input only. Makes 2 displays, one after the other. The new
//! windows show on your screen for a moment before they move.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, allow_on_your_screen, check, cut, fixture, instance, json, out, run,
    sh_lenient, skip, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};

const A: &str = "appturn-a";
const B: &str = "appturn-b";
const A_TITLE: &str = "Turn A";

fn main() -> ExitCode {
    if instance().is_none() {
        agent_screen_tests::e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    let electron = std::env::var("E2E_ELECTRON")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| out().join("Electron.app"));
    if !electron.exists() {
        skip("no Electron.app; copy one to target/e2e or set E2E_ELECTRON");
    }
    run(|| {
        allow_on_your_screen(
            "Electron",
            1500,
            "the harness's new window shows on your screen until the launch's catch moves it",
        );
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let control = Control::connect()?;
        let log = out().join("appturn.log");
        std::fs::remove_file(&log).ok();
        let mut pid = None;
        let mut displays = Vec::new();
        let result = test(&control, &electron, &log, &mut pid, &mut displays);
        // Only the instance this script started.
        if let Some(pid) = pid {
            std::process::Command::new("/bin/kill")
                .arg(pid.to_string())
                .status()
                .ok();
        }
        for (key, id) in displays {
            control
                .call("endDisplay", json!({ "sessionKey": key, "displayId": id }))
                .ok();
        }
        stop_test_app();
        result
    })
}

#[expect(clippy::too_many_lines, reason = "one linear scenario")]
fn test(
    control: &Control,
    electron: &std::path::Path,
    log: &std::path::Path,
    pid: &mut Option<u32>,
    displays: &mut Vec<(&'static str, Value)>,
) -> Result<()> {
    let before = harness_pids();
    // A starts the harness: an app an agent started, whose front Agent
    // Screen gives back when a window of it activates it. B asks the
    // running app for a window, which its File > New Window opens.
    let menu_log = log.display().to_string();
    let mut open = |key: &'static str, title: &str, start: bool| -> Result<(Value, u64)> {
        let made = control.call(
            "createDisplay",
            json!({ "sessionKey": key, "title": title, "width": 1000, "height": 700 }),
        )?;
        let id = made["displayId"].clone();
        displays.push((key, id.clone()));
        let mut launch = json!({ "sessionKey": key, "displayId": id, "app": electron.to_str() });
        if start {
            launch["arguments"] = json!([fixture("electron").to_str()]);
            launch["environment"] = json!({ "HARNESS_MENU_LOG": menu_log });
        }
        let launched = control.call("launchApp", launch)?;
        let window = launched["window"]["windowId"]
            .as_u64()
            .with_context(|| format!("{key}'s launch gave no window: {launched}"))?;
        Ok((id, window))
    };
    let (a, a_window) = open(A, A_TITLE, true)?;
    *pid = harness_pids().into_iter().find(|p| !before.contains(p));
    pid.context("the harness didn't start")?;
    // Its menu bar is up once Electron is ready.
    sleep_ms(1500);
    let (b, b_window) = open(B, "Turn B", false)?;
    check(
        "each session has its own window of the harness",
        a_window != b_window,
        format!("A {a_window}, B {b_window}"),
    );
    let a_field = field(control, A, &a, a_window)?;
    let b_field = field(control, B, &b, b_window)?;
    click(control, A, &a, a_window, a_field)?;
    click(control, B, &b, b_window, b_field)?;

    // 1 and 2: both type at once.
    let a_text = text('a', 3000);
    let b_text = text('b', 200);
    let a_typing = control.begin(
        "type",
        json!({ "sessionKey": A, "displayId": a, "text": a_text }),
    )?;
    sleep_ms(1000);
    let b_typed = control.call(
        "type",
        json!({ "sessionKey": B, "displayId": b, "text": b_text }),
    );
    let a_typed = a_typing.wait();
    check(
        "A's long type succeeds",
        a_typed.is_ok(),
        cut(&format!("{a_typed:?}"), 300),
    );
    let busy = refused_by_a(&b_typed);
    check(
        "B's type waited and typed, or failed with app_busy naming A and sent nothing",
        b_typed.is_ok() || busy,
        cut(&format!("{b_typed:?}"), 400),
    );
    let in_a = read(control, A, &a, a_window, a_field, &a_text)?;
    check(
        "A's field holds exactly A's text",
        in_a == a_text,
        landed(&in_a, &a_text),
    );
    let b_wanted = if b_typed.is_ok() { b_text.as_str() } else { "" };
    let in_b = read(control, B, &b, b_window, b_field, b_wanted)?;
    if b_typed.is_ok() {
        check(
            "B's field holds exactly B's text",
            in_b == b_text,
            landed(&in_b, &b_text),
        );
    } else {
        check(
            "B's field holds nothing: the refused call sent nothing",
            in_b.is_empty(),
            cut(&in_b, 120),
        );
    }

    // 3: B asks for a third window during A's long type, which adds to
    // what A's field holds, its caret still at the end.
    let before = in_a;
    let a_text = text('c', 3000);
    let a_typing = control.begin(
        "type",
        json!({ "sessionKey": A, "displayId": a, "text": a_text }),
    )?;
    sleep_ms(1000);
    let launched = control.call(
        "launchApp",
        json!({ "sessionKey": B, "displayId": b, "app": electron.to_str() }),
    );
    let a_typed = a_typing.wait();
    check(
        "A's long type succeeds while B launches",
        a_typed.is_ok(),
        cut(&format!("{a_typed:?}"), 300),
    );
    let third = launched
        .as_ref()
        .ok()
        .and_then(|v| v["window"]["windowId"].as_u64());
    check(
        "B's launch gets a third window, or fails with app_busy naming A",
        third.is_some_and(|w| w != a_window && w != b_window) || refused_by_a(&launched),
        cut(&format!("{launched:?}"), 400),
    );
    let in_a = read(
        control,
        A,
        &a,
        a_window,
        a_field,
        &format!("{before}{a_text}"),
    )?;
    let added = in_a.strip_prefix(&before);
    check(
        "A's text is complete: B's new window took none of it",
        added == Some(a_text.as_str()),
        added.map_or_else(
            || "the earlier text changed".into(),
            |added| landed(added, &a_text),
        ),
    );
    Ok(())
}

fn landed(field: &str, typed: &str) -> String {
    let same = field
        .chars()
        .zip(typed.chars())
        .take_while(|(f, t)| f == t)
        .count();
    let tail: String = field.chars().skip(same).take(60).collect();
    format!(
        "{} of {} characters, the same up to {same}, then {tail:?}",
        field.chars().count(),
        typed.chars().count(),
    )
}

/// `count` characters: `first`, then a digit every tenth, so a run moved
/// or lost shows.
fn text(first: char, count: usize) -> String {
    (0..count)
        .map(|i| match i % 10 {
            9 => char::from(b'0' + u8::try_from(i / 10 % 10).unwrap_or(0)),
            _ => first,
        })
        .collect()
}

/// Whether `reply` is an `app_busy` refusal that names session A and says
/// nothing was sent.
fn refused_by_a(reply: &Result<Value>) -> bool {
    reply.as_ref().err().is_some_and(|e| {
        let said = e.to_string();
        said.contains("app_busy") && said.contains(A_TITLE) && said.contains("Nothing was sent")
    })
}

/// The number of the page's text field, `#field`, in `window`'s tree.
fn field(control: &Control, key: &str, id: &Value, window: u64) -> Result<u64> {
    let tree = control.call(
        "windowState",
        json!({ "sessionKey": key, "displayId": id, "windowId": window }),
    )?["tree"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    tree.lines()
        .find(|line| {
            let line = line.to_lowercase();
            line.contains("textfield") || line.contains("text field")
        })
        .and_then(|line| {
            let rest = line.trim_start().strip_prefix('[')?;
            rest.split_once(']')?.0.parse().ok()
        })
        .with_context(|| format!("no text field in window {window}: {}", cut(&tree, 600)))
}

fn click(control: &Control, key: &str, id: &Value, window: u64, element: u64) -> Result<()> {
    control.call(
        "elementAction",
        json!({ "sessionKey": key, "displayId": id, "windowId": window, "element": element, "action": "click" }),
    )?;
    sleep_ms(300);
    Ok(())
}

/// The field's text once it holds `want`, or once it has stopped changing
/// for 8 s: the page takes keys in well after the `type` call returns,
/// in bursts, hundreds of characters behind at the end of 3000.
fn read(
    control: &Control,
    key: &str,
    id: &Value,
    window: u64,
    element: u64,
    want: &str,
) -> Result<String> {
    let once = || -> Result<String> {
        let read = control.call(
            "elementAction",
            json!({ "sessionKey": key, "displayId": id, "windowId": window, "element": element, "action": "read_text" }),
        );
        Ok(match read {
            Ok(v) => v["text"].as_str().unwrap_or_default().to_string(),
            Err(e) if e.to_string().contains("no text") => String::new(),
            Err(e) => return Err(e),
        })
    };
    let mut last = once()?;
    let mut still = 0;
    for _ in 0..90 {
        if last == want || still >= 8 {
            break;
        }
        sleep_ms(1000);
        let now = once()?;
        still = if now == last { still + 1 } else { 0 };
        last = now;
    }
    Ok(last)
}

/// Electron harness processes now: the main process of each instance.
fn harness_pids() -> Vec<u32> {
    sh_lenient("/usr/bin/pgrep", &["-x", "Electron"])
        .split_whitespace()
        .filter_map(|p| p.parse().ok())
        .collect()
}
