//! A connected phone through the one display API (ADR 0033), on a
//! synthetic test phone, so no real device is touched:
//!
//! - `useDisplay` with `phone` asks on the Phone Access Request card in
//!   Ask, attaches once the user allows it, and answers with a display
//!   handle of kind `phone`, a screenshot and the connected phones.
//! - `click`, `drag`, `scroll`, `type` and `key` on that handle reach the
//!   phone as tap, double tap, long press, swipe, scroll, typing and a
//!   phone key; Mac-only methods are refused.
//! - `listWindows`, `windowState` and `elementAction` read and press the
//!   phone's element tree.
//! - A Takeover refuses input until the user hands the phone back, and
//!   `waitForControl` hears the hand-back.
//! - A Help Request shows on the Help Card as a display's, without a
//!   Takeover: Later puts it away, Continue answers `waitForControl`. A
//!   Control Request during a Takeover shows Let It Continue and Keep
//!   Control; Keep Control keeps the Takeover, Let It Continue hands back.
//! - `endDisplay` detaches, and the handle then answers `ended`.
//! - Disconnect and Remove in the phone's Viewer, Quit and Reopen ask first
//!   while an agent uses the phone, and name it. The agent goes on while the
//!   alert is up and after Cancel; Disconnect asks again when another
//!   session took the phone meanwhile, then cuts it off, and Quit no longer
//!   asks.
//!
//! The access, help and control cards, the Viewer and the alerts show on your screen for a moment. No virtual display,
//! nothing moves your pointer.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e phonescreen

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, capture_window, check, debug_pid, json, put_back_autonomy, run_e2e_only,
    set_autonomy_file, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::Result;

const SESSION: &str = "e2e-phonescreen";
const OTHER_SESSION: &str = "e2e-phonescreen-other";
const PHONE: &str = "android:e2e-phonescreen";
const ENDED_PHONE: &str = "android:e2e-phonescreen-ended";

fn main() -> ExitCode {
    run_e2e_only(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({
            "mode": "ask", "protected": [],
        }))?;
        let result = start_test_app(&[]).and_then(|()| test());
        if let Ok(control) = Control::connect() {
            for phone in [PHONE, ENDED_PHONE] {
                control
                    .call("debugRemovePhone", json!({ "phoneId": phone }))
                    .ok();
            }
        }
        stop_test_app();
        put_back_autonomy(before);
        result
    })
}

fn code(reply: &agent_screen_tests::control::Reply) -> String {
    reply
        .error
        .as_ref()
        .map(|e| e.code.clone())
        .unwrap_or_default()
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let d = attach_phone(&control, PHONE, SESSION)?;
    input_reaches_phone(&control, d)?;
    mac_only_methods_refused(&control, d)?;
    element_tree(&control, d)?;
    takeover_refuses_input(&control, d)?;
    help_and_control_cards(&control, d)?;
    detach(&control, d)?;
    let d = attach_phone(&control, ENDED_PHONE, SESSION)?;
    ending_asks_first(&control, d)
}

fn attach_phone(control: &Control, phone: &str, session: &str) -> Result<u64> {
    let registered = control.call(
        "debugRegisterPhone",
        json!({
            "phoneId": phone, "name": "E2E Pixel", "platform": "android",
            "width": 1080, "height": 2400, "isPhysical": false,
        }),
    )?;
    let handle = registered["displayId"].as_u64().unwrap_or_default();
    check(
        "a phone gets a display handle",
        handle >= 0x7E00_0000,
        registered.to_string(),
    );

    // Ask: the Phone Access Request card waits for the user's Allow.
    let asked = control.begin(
        "useDisplay",
        json!({ "sessionKey": session, "client": "e2e", "phone": phone, "title": "phonescreen" }),
    )?;
    let mut answered = json!(null);
    for _ in 0..50 {
        sleep_ms(100);
        answered = control.call("debugAnswerPhone", json!({ "allow": true }))?;
        if answered["answered"] == true {
            break;
        }
    }
    check(
        "Ask shows the Phone Access Request card",
        answered["answered"] == true && answered["phoneId"] == phone,
        answered.to_string(),
    );
    let attached = asked.wait()?;
    let note = attached["note"].as_str().unwrap_or_default();
    check(
        "an Android attachment still offers element actions",
        note.contains("get_window_state") && note.contains("act_on_element"),
        note,
    );
    check(
        "useDisplay with phone attaches it as a phone display",
        attached["displayKind"] == "phone"
            && attached["displayId"] == handle
            && attached["width"] == 1080
            && attached["height"] == 2400,
        attached.to_string(),
    );
    check(
        "the reply carries a screenshot and the connected phones",
        attached["data"].as_str().is_some_and(|d| !d.is_empty())
            && attached["phones"]
                .as_array()
                .is_some_and(|l| l.iter().any(|p| p["displayId"] == handle)),
        format!("phones: {}", attached["phones"]),
    );
    Ok(handle)
}

fn input_reaches_phone(control: &Control, d: u64) -> Result<()> {
    for (method, params) in [
        ("click", json!({ "displayId": d, "x": 540, "y": 1200 })),
        (
            "click",
            json!({ "displayId": d, "x": 540, "y": 1200, "count": 2 }),
        ),
        (
            "click",
            json!({ "displayId": d, "x": 540, "y": 1200, "button": "right" }),
        ),
        (
            "drag",
            json!({ "displayId": d, "fromX": 540, "fromY": 2000, "toX": 540, "toY": 600 }),
        ),
        (
            "scroll",
            json!({ "displayId": d, "x": 540, "y": 1200, "deltaX": 0, "deltaY": -3 }),
        ),
        ("type", json!({ "displayId": d, "text": "hello" })),
        ("key", json!({ "displayId": d, "keys": "home" })),
    ] {
        let r = control.send(method, params.clone())?;
        check(
            &format!("{method} {params} reaches the phone"),
            r.error.is_none(),
            format!("{:?}", r.error),
        );
    }
    let actions = control.call("debugPhoneActions", json!({ "phoneId": PHONE }))?;
    let want = json!([
        "Tap",
        "DoubleTap",
        "LongPress",
        "Swipe",
        "Scroll",
        "Type",
        "Key"
    ]);
    check(
        "they arrive as tap, double tap, long press, swipe, scroll, type and key",
        actions["actions"] == want,
        actions.to_string(),
    );
    let shot = control.call("screenshot", json!({ "displayId": d }))?;
    let state = control.call("debugPhones", json!({}))?;
    check(
        "agent screenshots do not populate an unwatched phone stream",
        state["phoneStreams"][PHONE].is_null(),
        state["phoneStreams"][PHONE].to_string(),
    );
    check(
        "screenshot returns the phone's picture",
        shot["width"] == 1080 && shot["data"].as_str().is_some(),
        format!("{}x{}", shot["width"], shot["height"]),
    );
    Ok(())
}

fn mac_only_methods_refused(control: &Control, d: u64) -> Result<()> {
    for (method, params) in [
        ("mouseDown", json!({ "displayId": d, "x": 1, "y": 1 })),
        ("placeWindow", json!({ "displayId": d, "windowId": 1 })),
        ("recordStart", json!({ "displayId": d })),
        ("key", json!({ "displayId": d, "keys": "cmd+c" })),
        (
            "click",
            json!({ "displayId": d, "x": 1, "y": 1, "count": 3 }),
        ),
    ] {
        let r = control.send(method, params.clone())?;
        check(
            &format!("{method} {params} is refused on a phone"),
            code(&r) == "invalid",
            format!("{:?}", r.error),
        );
    }
    Ok(())
}

fn element_tree(control: &Control, d: u64) -> Result<()> {
    let windows = control.call("listWindows", json!({ "displayId": d }))?;
    check(
        "listWindows names the screen as window 1 and lists the apps",
        windows["windows"][0]["windowId"] == 1
            && windows["apps"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == "com.example.demo")),
        windows.to_string(),
    );
    let state = control.call(
        "windowState",
        json!({ "displayId": d, "windowId": 1, "image": false }),
    )?;
    check(
        "windowState reads the numbered tree",
        state["elements"] == 2
            && state["tree"]
                .as_str()
                .is_some_and(|t| t.contains("Continue")),
        state.to_string(),
    );
    let read = control.call(
        "elementAction",
        json!({ "displayId": d, "windowId": 1, "element": 1, "action": "read_text" }),
    )?;
    check(
        "read_text reads an element",
        read["text"] == "Continue",
        read.to_string(),
    );
    let pressed = control.send(
        "elementAction",
        json!({ "displayId": d, "windowId": 1, "element": 2, "action": "set_value", "value": "maps" }),
    )?;
    let actions = control.call("debugPhoneActions", json!({ "phoneId": PHONE }))?;
    let tail: Vec<_> = actions["actions"]
        .as_array()
        .map(|a| a.iter().rev().take(2).rev().cloned().collect())
        .unwrap_or_default();
    check(
        "set_value taps the field and types",
        pressed.error.is_none() && tail == [json!("Tap"), json!("Type")],
        format!("{:?} {tail:?}", pressed.error),
    );
    Ok(())
}

fn takeover_refuses_input(control: &Control, d: u64) -> Result<()> {
    control.call(
        "debugPhoneTakeover",
        json!({ "phoneId": PHONE, "active": true }),
    )?;
    let r = control.send("click", json!({ "displayId": d, "x": 5, "y": 5 }))?;
    check(
        "a Takeover refuses input",
        code(&r) == "takeover",
        format!("{:?}", r.error),
    );
    let waited = control.call(
        "waitForControl",
        json!({ "displayId": d, "timeoutSeconds": 0.3 }),
    )?;
    check(
        "waitForControl times out while the user has it",
        waited["resolution"] == "timedOut",
        waited.to_string(),
    );
    let waiting = control.begin(
        "waitForControl",
        json!({ "displayId": d, "timeoutSeconds": 10 }),
    )?;
    sleep_ms(200);
    control.call(
        "debugPhoneTakeover",
        json!({ "phoneId": PHONE, "active": false }),
    )?;
    let back = waiting.wait()?;
    check(
        "waitForControl hears the hand-back",
        back["resolution"] == "handedBack",
        back.to_string(),
    );
    let r = control.send("click", json!({ "displayId": d, "x": 5, "y": 5 }))?;
    check(
        "input works again after the hand-back",
        r.error.is_none(),
        format!("{:?}", r.error),
    );
    Ok(())
}

fn detach(control: &Control, d: u64) -> Result<()> {
    let ended = control.call("endDisplay", json!({ "displayId": d }))?;
    check(
        "endDisplay detaches the phone",
        ended["ended"] == true && ended["displayKind"] == "phone",
        ended.to_string(),
    );
    let r = control.send("click", json!({ "displayId": d, "x": 5, "y": 5 }))?;
    check(
        "the handle answers ended afterwards",
        code(&r) == "ended",
        format!("{:?}", r.error),
    );
    Ok(())
}

/// The Help Card's painted buttons, as `debugCard` reports them.
fn card_buttons(control: &Control) -> Result<Vec<String>> {
    let card = control.call("debugCard", json!({}))?;
    Ok(card["buttons"]
        .as_object()
        .map(|b| b.keys().cloned().collect())
        .unwrap_or_default())
}

/// A phone's Help and Control Requests on the Help Card (ADR 0033).
fn help_and_control_cards(control: &Control, d: u64) -> Result<()> {
    let show =
        |surface: &str| control.call("debugShow", json!({ "surface": surface, "phoneId": PHONE }));
    control.call(
        "requestHelp",
        json!({ "displayId": d, "reason": "Sign in on the phone" }),
    )?;
    sleep_ms(600);
    let buttons = card_buttons(control)?;
    check(
        "a phone's Help Request shows the Help Card",
        [
            "phone-help-take-over",
            "phone-help-continue",
            "phone-help-later",
        ]
        .iter()
        .all(|b| buttons.iter().any(|x| x == b)),
        format!("{buttons:?}"),
    );
    let icon = control.call("debugIcon", json!({}))?;
    check(
        "the menu bar icon counts it",
        icon["askingCount"].as_u64().unwrap_or(0) >= 1,
        icon.to_string(),
    );
    let r = control.send("click", json!({ "displayId": d, "x": 5, "y": 5 }))?;
    check(
        "a Help Request opens no Takeover",
        r.error.is_none(),
        format!("{:?}", r.error),
    );
    show("phone-help-later")?;
    let buttons = card_buttons(control)?;
    check(
        "Later puts the card away",
        !buttons.iter().any(|b| b.starts_with("phone-help")),
        format!("{buttons:?}"),
    );
    control.call(
        "requestHelp",
        json!({ "displayId": d, "reason": "Sign in again" }),
    )?;
    let waiting = control.begin(
        "waitForControl",
        json!({ "displayId": d, "timeoutSeconds": 10 }),
    )?;
    sleep_ms(300);
    show("phone-help-continue")?;
    let back = waiting.wait()?;
    check(
        "Continue answers waitForControl",
        back["resolution"] == "handedBack",
        back.to_string(),
    );

    control.call(
        "debugPhoneTakeover",
        json!({ "phoneId": PHONE, "active": true }),
    )?;
    control.call(
        "requestControl",
        json!({ "displayId": d, "reason": "Ready when you are" }),
    )?;
    sleep_ms(600);
    let buttons = card_buttons(control)?;
    check(
        "a phone's Control Request shows Let It Continue and Keep Control",
        ["phone-control-continue", "phone-control-keep"]
            .iter()
            .all(|b| buttons.iter().any(|x| x == b)),
        format!("{buttons:?}"),
    );
    show("phone-control-keep")?;
    let r = control.send("click", json!({ "displayId": d, "x": 5, "y": 5 }))?;
    let buttons = card_buttons(control)?;
    check(
        "Keep Control keeps the Takeover and puts the card away",
        code(&r) == "takeover" && !buttons.iter().any(|b| b.starts_with("phone-control")),
        format!("{:?} {buttons:?}", r.error),
    );
    control.call(
        "requestControl",
        json!({ "displayId": d, "reason": "Ready now" }),
    )?;
    let waiting = control.begin(
        "waitForControl",
        json!({ "displayId": d, "timeoutSeconds": 10 }),
    )?;
    sleep_ms(300);
    show("phone-control-continue")?;
    let back = waiting.wait()?;
    check(
        "Let It Continue hands the phone back",
        back["resolution"] == "handedBack",
        back.to_string(),
    );
    Ok(())
}

/// The alert on screen, once it shows; an error when none does.
fn alert(control: &Control) -> Result<Value> {
    for _ in 0..20 {
        let shown = control.call("debugAlert", json!({}))?;
        if shown["title"].is_string() {
            return Ok(shown);
        }
        sleep_ms(100);
    }
    anyhow::bail!("no alert showed")
}

fn agent_clicks(control: &Control, d: u64) -> Result<Option<String>> {
    let reply = control.send("click", json!({ "displayId": d, "x": 5, "y": 5 }))?;
    Ok(reply.error.map(|e| e.code))
}

/// Dismissals through the user's own controls (`CONTEXT.md`).
fn ending_asks_first(control: &Control, d: u64) -> Result<()> {
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": ENDED_PHONE }),
    )?;
    // The Viewer springs open from the menu bar.
    sleep_ms(1500);
    let press = |target: &str| match target {
        "quit" | "reopen" => control.call("debugShow", json!({ "surface": target })),
        _ => control.call("debugPhoneViewerClick", json!({ "control": target })),
    };
    for target in ["phone-disconnect", "phone-remove", "quit", "reopen"] {
        press(target)?;
        let shown = alert(control)?;
        check(
            &format!("{target} asks first and names the agent"),
            shown["text"]
                .as_str()
                .is_some_and(|t| t.contains("e2e · phonescreen")),
            shown.to_string(),
        );
        if let Some(id) = shown["windowId"].as_u64() {
            capture_window(&format!("ending-{target}"), id)?;
        }
        control.call("debugShow", json!({ "surface": "quit" }))?;
        sleep_ms(200);
        let still = control.call("debugAlert", json!({}))?;
        check(
            &format!("{target}: no second question opens over it"),
            still == shown,
            still.to_string(),
        );
        let during = agent_clicks(control, d)?;
        control.call("debugAlert", json!({ "answer": false }))?;
        sleep_ms(300);
        let after = agent_clicks(control, d)?;
        check(
            &format!("{target}: the agent goes on during the alert and after Cancel"),
            during.is_none() && after.is_none(),
            format!("during {during:?}, after {after:?}"),
        );
    }
    press("phone-disconnect")?;
    alert(control)?;
    control.call("endDisplay", json!({ "displayId": d }))?;
    let d = attach_phone(control, ENDED_PHONE, OTHER_SESSION)?;
    control.call("debugAlert", json!({ "answer": true }))?;
    sleep_ms(300);
    let asked = alert(control)?;
    let goes_on = agent_clicks(control, d)?;
    check(
        "another session of the same client that came meanwhile is asked about again",
        asked["title"].is_string() && goes_on.is_none(),
        format!("{asked}, {goes_on:?}"),
    );
    control.call("debugAlert", json!({ "answer": true }))?;
    sleep_ms(300);
    let after = agent_clicks(control, d)?;
    check(
        "Disconnect cuts the agent off once the user says so",
        after.as_deref() == Some("ended"),
        format!("{after:?}"),
    );
    // The app may be gone before it answers.
    press("quit").ok();
    for _ in 0..50 {
        if debug_pid().is_none() {
            break;
        }
        sleep_ms(100);
    }
    check(
        "Quit asks nothing once no agent would lose a screen",
        debug_pid().is_none(),
        "",
    );
    Ok(())
}
