//! One browser, two windows (#110): the user works in one window of an
//! app while the agent works in another of its windows on its Agent
//! Display. The app is the user's front app, so posted keys reach its key
//! window, the user's, and a posted click would make the agent's window
//! key and take the user's typing.
//!
//! The Electron harness in `HARNESS_PAIR` mode stands in for the browser. It
//! starts with `open`, as an app the user started, so it has no DevTools
//! pipe. Its agent window opens on the display; its user window opens on
//! your main screen, and the script brings the app to the front, where it
//! makes that window key. Both pages log every key, input, focus and click
//! to a file.
//!
//! In that state: a click on the agent's field, `type`, Return, a click on
//! the agent's button, and Tab. Each either reaches the agent's page or
//! fails and names the user's window, and the user's window never loses
//! key focus or sees an event. The agent's select gets a click, a press,
//! `set_value` and Return: none opens its menu, which would take the user's
//! keyboard, and each answer says nothing was chosen. A click on a link
//! whose page cancels it succeeds with changed false; the button and the
//! submit, which change the page, say changed true. A click on the page's
//! own expander, a span with role button, presses it open. A plain key,
//! which has no accessibility route there, waits in the Input Queue
//! (#219): the call answers `input_pending`, the same call again or
//! `input_queue wait` runs it in the agent's page once your front app
//! comes back, with your app staying in front (sampled every 10 ms), and
//! a withdrawn key never runs. Switching back to the harness then lands in
//! its user window. A queued double click runs the same way, and one whose
//! control changed while it waited is not sent. With the harness in front
//! again, a real click on Let the agent continue, beside the Viewer's
//! waiting line, runs a queued key at once, and the harness is back in
//! front with its user window key. Then, with your front app back, the
//! same harness takes posted keys as before.
//!
//! Needs an Electron.app: `target/e2e/Electron.app`, or `E2E_ELECTRON`.
//! Puts a window and the front on your main screen for about two
//! minutes, and clicks the Viewer once with the real pointer; keep your
//! hands off the keyboard and mouse.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e sharedbrowser
//!
//! Makes 1 display.

use std::process::ExitCode;

use agent_screen_tests::sharedbrowser_cases::{
    KEY, agent_key, agent_window, element, expander, focus_unknown, focused_window, form,
    front_app, harness_in_front, has, key, large_page, lines, menu_bar, names_users_window, queued,
    rect, request_number, said, select_and_link, tree, user_input, user_touched,
};
use agent_screen_tests::{
    Control, Value, allow_on_your_screen, check, cut, e2e_eprintln, e2e_println, fixture,
    fronts_during, hid, instance, json, out, restore, run, sh_lenient, skip, sleep_ms, snapshot,
    start_test_app, stop_test_app, tool, wait_for_idle,
};
use anyhow::{Context, Result, bail};

fn main() -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    let electron = std::env::var("E2E_ELECTRON")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| out().join("Electron.app"));
    if !electron.exists() {
        skip("no Electron.app; copy one to target/e2e or set E2E_ELECTRON");
    }
    if !wait_for_idle() {
        return ExitCode::FAILURE;
    }
    run(|| {
        allow_on_your_screen(
            "Electron",
            180_000,
            "the harness's user window stands in for your own browser window, on your screen on purpose",
        );
        let before = snapshot();
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let control = Control::connect()?;
        let made = control.call(
            "createDisplay",
            json!({ "sessionKey": KEY, "title": "Shared browser", "width": 1280, "height": 800 }),
        )?;
        let id = made["displayId"].clone();
        let log = out().join("sharedbrowser-keys.log");
        std::fs::remove_file(&log).ok();
        let result = test(&control, &id, &electron, &log, &before.front);
        quit_harness();
        control
            .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
            .ok();
        restore(&before);
        stop_test_app();
        result
    })
}

/// This checkout's harness only: another worktree may run its own.
fn quit_harness() {
    let _ = sh_lenient(
        "/usr/bin/pkill",
        &["-f", fixture("electron").to_str().unwrap_or_default()],
    );
    sleep_ms(1000);
}

/// A click or type request at a point of the agent's window.
fn at(id: &Value, (x, y): (i64, i64)) -> Value {
    json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y })
}

fn test(
    control: &Control,
    id: &Value,
    electron: &std::path::Path,
    log: &std::path::Path,
    your_front: &str,
) -> Result<()> {
    let window = open_harness(control, id, electron, log)?;
    let window_id = window["windowId"].as_u64().context("windowId")?;
    // Given to the display as the user would hand over a window of theirs,
    // so Agent Screen claims it and AeroSpace leaves it there once the app
    // comes to the front. The agent's windows of a running browser come
    // this way, or by launch_app.
    control.call(
        "debugHandOver",
        json!({ "displayId": id, "windowId": window_id }),
    )?;
    sleep_ms(800);
    let (pid, from) = bring_harness_to_front(control, id, log)?;
    let pid = pid.as_str();
    // Actions the harness's front blocks wait in the Input Queue; a short
    // wait keeps their checks fast.
    control.call("debugFrontWait", json!({ "ms": 1500 }))?;
    let tree0 = tree(control, id, window_id)?;
    let (_, field) = element(&tree0, "agent field")?;
    let (_, press) = element(&tree0, "agent press")?;

    // The user's app is in front with their window key.
    agent_field_and_button(control, id, window_id, log, from, (field, press))?;
    form(control, id, window_id, log, pid)?;
    select_and_link(control, id, window_id, log, pid)?;
    expander(control, id, window_id, log, pid)?;
    large_page(control, id, window_id, log)?;
    focus_unknown(control, id, window_id, log, pid)?;
    menu_bar(control, id, window_id, log, pid)?;

    let seen = lines(log, from);
    let touched = user_touched(&seen);
    check(
        "the user's window kept key focus and saw no event",
        touched.is_empty(),
        format!("{touched:?}"),
    );
    check(
        "the harness is still the front app",
        front_app() == "Electron",
        front_app(),
    );
    e2e_println!("     log meanwhile: {seen:?}");

    // Your front app back: the harness is in the background, and posted
    // keys reach the agent's window as before.
    if your_front.is_empty() || your_front == "Electron" {
        e2e_println!(
            "     no front app of yours to bring back; the queued and background cases are left out"
        );
        return Ok(());
    }
    queued(control, id, window_id, log, pid, your_front)?;
    held(control, id, log, pid)?;
    sh_lenient(
        "/usr/bin/osascript",
        &[
            "-e",
            &format!("tell application \"{your_front}\" to activate"),
        ],
    );
    sleep_ms(800);
    background_takes_posted_keys(control, id, log, field);
    Ok(())
}

/// Opens the harness and waits for its agent window to show on the display.
fn open_harness(
    control: &Control,
    id: &Value,
    electron: &std::path::Path,
    log: &std::path::Path,
) -> Result<Value> {
    sh_lenient(
        "/usr/bin/open",
        &[
            "-n",
            "-g",
            "--env",
            "HARNESS_PAIR=1",
            "--env",
            &format!("HARNESS_DISPLAY={id}"),
            "--env",
            &format!("HARNESS_KEY_LOG={}", log.display()),
            "-a",
            electron.to_str().unwrap_or_default(),
            "--args",
            fixture("electron").to_str().unwrap_or_default(),
        ],
    );
    let mut window = None;
    for _ in 0..60 {
        if has(&lines(log, 0), "ready") {
            window = agent_window(control, id)?;
            if window.is_some() {
                break;
            }
        }
        sleep_ms(250);
    }
    window.with_context(|| {
        format!(
            "the harness's agent window didn't show on the display; log: {:?}",
            lines(log, 0)
        )
    })
}

/// The user working in the harness: it comes to the front, and its user
/// window becomes key. Returns the harness's pid and the log length then.
fn bring_harness_to_front(
    control: &Control,
    id: &Value,
    log: &std::path::Path,
) -> Result<(String, usize)> {
    let pid = lines(log, 0)
        .iter()
        .find_map(|l| l.strip_prefix("ready ").map(str::to_string))
        .context("the harness's log names no pid")?;
    // Another app may take the front back right away, as Orca has once a
    // notice arrived: then bring the harness forward once more.
    for _ in 0..2 {
        sh_lenient(
            "/usr/bin/osascript",
            &[
                "-e",
                &format!(
                    "tell application \"System Events\" to set frontmost of (first process whose unix id is {pid}) to true"
                ),
            ],
        );
        sleep_ms(1500);
        let key = lines(log, 0)
            .iter()
            .rev()
            .find(|l| l.starts_with("win user") || l.starts_with("win agent"))
            .is_some_and(|l| l == "win user focus");
        if key && front_app() == "Electron" {
            break;
        }
        e2e_println!("     the harness didn't stay in front with its user window key; once more");
    }
    if agent_window(control, id)?.is_none() {
        let electron_on_main: Vec<String> = sh_lenient(tool("onscreen")?, &["main"])
            .lines()
            .filter(|l| l.contains("\"Electron\""))
            .map(String::from)
            .collect();
        let aerospace = sh_lenient(
            "aerospace",
            &[
                "list-windows",
                "--all",
                "--format",
                "%{window-id}|%{app-name}|%{window-title}|%{workspace}|%{monitor-name}",
            ],
        );
        bail!(
            "the agent window left the display when the harness came to the front: on your main screen {electron_on_main:?}; AeroSpace: {:?}; log {:?}",
            aerospace
                .lines()
                .filter(|l| l.contains("Electron"))
                .collect::<Vec<_>>(),
            lines(log, 0)
        );
    }
    let start = lines(log, 0);
    let user_key = start
        .iter()
        .rev()
        .find(|l| l.starts_with("win user"))
        .is_some_and(|l| l == "win user focus");
    if !user_key || front_app() != "Electron" {
        bail!(
            "the harness isn't in front with its user window key, so the test can't begin: front {}, log {start:?}",
            front_app()
        );
    }
    Ok((pid, start.len()))
}

/// Click, type, Return and a button press in the agent's window while the
/// user's window is key.
fn agent_field_and_button(
    control: &Control,
    id: &Value,
    window_id: u64,
    log: &std::path::Path,
    from: usize,
    (field, press): ((i64, i64), (i64, i64)),
) -> Result<()> {
    let clicked = control.call("click", at(id, field));
    sleep_ms(300);
    e2e_println!(
        "     click on the agent's field: {}",
        cut(&said(&clicked), 400)
    );
    let typed = control.call(
        "type",
        json!({ "sessionKey": KEY, "displayId": id, "text": "hello" }),
    );
    sleep_ms(500);
    let (line, _) = element(&tree(control, id, window_id)?, "agent field")?;
    let seen = lines(log, from);
    check(
        "type puts the text in the agent's field",
        typed.is_ok() && line.contains("hello"),
        format!("{} | field: {line}", cut(&said(&typed), 400)),
    );
    check(
        "the reply says it went through accessibility, without key events",
        typed
            .as_ref()
            .is_ok_and(|v| v["route"] == "accessibility" && !has(&seen, "pair agent keydown")),
        cut(&said(&typed), 400),
    );

    let returned = control.call(
        "key",
        json!({ "sessionKey": KEY, "displayId": id, "keys": "Return" }),
    );
    sleep_ms(500);
    let seen = lines(log, from);
    check(
        "Return submits the agent's form, or fails naming the user's window",
        (returned.is_ok() && has(&seen, "pair agent submit \"hello\""))
            || (returned.is_err() && names_users_window(&returned)),
        cut(&said(&returned), 400),
    );

    let pressed = control.call("click", at(id, press));
    sleep_ms(500);
    let seen = lines(log, from);
    check(
        "a click on the agent's button presses it, and the answer says the window changed (changed true)",
        pressed.as_ref().is_ok_and(|v| v["changed"] == true) && has(&seen, "pair agent click 1"),
        format!("{} | log {seen:?}", cut(&said(&pressed), 600)),
    );
    Ok(())
}

/// With your front app back, the harness is in the background and takes
/// posted keys in the agent's window, and its user window sees none.
fn background_takes_posted_keys(
    control: &Control,
    id: &Value,
    log: &std::path::Path,
    field: (i64, i64),
) {
    let from = lines(log, 0).len();
    let clicked = control.call("click", at(id, field));
    sleep_ms(300);
    let typed = control.call(
        "type",
        json!({ "sessionKey": KEY, "displayId": id, "text": "w" }),
    );
    sleep_ms(500);
    let seen = lines(log, from);
    check(
        "in the background, the harness takes posted keys in the agent's field",
        clicked.is_ok() && typed.is_ok() && has(&seen, "pair agent keydown \"w\""),
        format!("{} {} | log {seen:?}", said(&clicked), said(&typed)),
    );
    let touched: Vec<_> = user_touched(&seen)
        .into_iter()
        // In the background the agent's window may be key, which the
        // user's window isn't once your app is in front.
        .filter(|l| {
            ![
                "win user blur",
                "win agent focus",
                "pair user page-blur false",
            ]
            .contains(&l.as_str())
        })
        .collect();
    check(
        "and nothing reaches its user window",
        touched.is_empty(),
        format!("{touched:?}"),
    );
}

/// "Let the agent continue" (ADR 0013, the front hold): with the harness
/// in front and its user window key, a queued key runs at once when the
/// user presses the button beside the Viewer's waiting line, a real click.
/// Agent Screen holds the front for that moment: the key reaches the
/// agent's page, the user's page sees none of it, and the harness is back
/// in front with its user window key.
fn held(control: &Control, id: &Value, log: &std::path::Path, pid: &str) -> Result<()> {
    control.call("debugFrontWait", json!({ "ms": 1500 }))?;
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(1200);
    if !harness_in_front(pid, log) {
        bail!(
            "the harness didn't come back to the front with its user window key: front {}",
            front_app()
        );
    }
    let from = lines(log, 0).len();
    let pending = key(control, id, "v");
    let n = request_number(&pending);
    check(
        "with the Viewer open, a key beside the user's window still answers input_pending",
        said(&pending).contains("input_pending") && n.is_some(),
        cut(&said(&pending), 300),
    );
    sleep_ms(300);
    let viewer = control.call("debugViewer", json!({}))?;
    let frame = rect(&viewer["frame"]);
    let button = rect(&viewer["letContinue"]);
    check(
        "the Viewer header shows Let the agent continue beside the waiting line",
        frame.is_some() && button.is_some(),
        viewer.to_string(),
    );
    let (Some(frame), Some(button), Some(n)) = (frame, button, n) else {
        return Ok(());
    };
    let x = frame[0] + button[0] + button[2] / 2.0;
    let y = frame[1] + button[1] + button[3] / 2.0;
    e2e_println!("     actual HID click Let the agent continue at ({x}, {y})");
    let (_, fronts) = fronts_during(4, None, || {
        let clicked = hid(&["click", &x.to_string(), &y.to_string()]);
        sleep_ms(2500);
        clicked
    })?;
    let seen = lines(log, from);
    e2e_println!("     fronts: {fronts:?}");
    check(
        "the press runs the queued key in the agent's page, and the user's page sees nothing",
        agent_key(&seen, "v") && user_input(&seen).is_empty(),
        format!("{seen:?}"),
    );
    let last_focus = seen
        .iter()
        .rev()
        .find(|l| l.starts_with("win user") || l.starts_with("win agent"))
        .cloned();
    check(
        "the harness is back in front with its user window key",
        front_app() == "Electron" && focused_window(pid) == "pair user",
        format!(
            "front {}, focused {}, last focus line {last_focus:?}",
            front_app(),
            focused_window(pid)
        ),
    );
    let waited = control.call(
        "inputQueue",
        json!({ "sessionKey": KEY, "displayId": id, "action": "wait", "requestId": n }),
    );
    check(
        "input_queue wait then reads the key's result, which names the press",
        said(&waited).contains("Let the agent continue"),
        cut(&said(&waited), 600),
    );
    let hold = control.call("debugKeyHold", json!({}))?;
    e2e_println!("     key hold: {hold}");
    Ok(())
}
