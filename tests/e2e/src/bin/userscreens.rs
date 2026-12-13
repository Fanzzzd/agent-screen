//! Agents on the user's screens (ADR 0032), with no input sent:
//!
//! - `useDisplay` answers `disabled` while "Allow agents on your screens"
//!   is off; its switch asks first, Cancel leaves it off, and once Turn
//!   On turns it on the main screen attaches.
//! - On the User Display, window tools (`placeWindow`, `setDisposition`,
//!   `recordStart`) are refused.
//! - No restrictions turns on only after its confirmation; Cancel leaves it
//!   off. Once on it is saved in the e2e store and stays on through Stop
//!   and a restart of the app. Only its own switch turns it off.
//! - Turning "Allow agents on your screens" off detaches the screen.
//!
//! Settings shows on the user's screen. No virtual display, no input.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e userscreens

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, check, e2e_eprintln, instance, json, put_back_autonomy, run, set_autonomy_file,
    sleep_ms, start_test_app, stop_test_app, stored_autonomy,
};
use anyhow::Result;

const SESSION: &str = "e2e-userscreens";

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({
            "mode": "ask", "protected": [],
        }))?;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test());
        if let Ok(control) = Control::connect() {
            control
                .call(
                    "debugShow",
                    json!({ "surface": "autonomy-unrestricted-off" }),
                )
                .ok();
            control
                .call(
                    "debugShow",
                    json!({ "surface": "autonomy-user-displays-off" }),
                )
                .ok();
            control
                .call("debugShow", json!({ "surface": "setup-close" }))
                .ok();
        }
        stop_test_app();
        put_back_autonomy(before);
        result
    })
}

fn show(control: &Control, surface: &str) -> Result<Value> {
    let reply = control.call("debugShow", json!({ "surface": surface }))?;
    sleep_ms(200);
    Ok(reply)
}

/// The e2e instance's Autonomy Mode record, as the app saved it.
fn stored() -> Value {
    stored_autonomy()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null)
}

fn use_main(control: &Control) -> Result<agent_screen_tests::control::Reply> {
    control.send(
        "useDisplay",
        json!({ "sessionKey": SESSION, "screen": "main", "title": "userscreens" }),
    )
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let state = |c: &Control| c.call("debugAutonomy", json!({}));

    // Off by default: use_display says what the user has to turn on.
    let r = use_main(&control)?;
    let code = r.error.as_ref().map(|e| e.code.clone()).unwrap_or_default();
    check(
        "useDisplay is disabled while the setting is off",
        code == "disabled",
        format!("{:?}", r.error),
    );

    // The switch asks first, and Cancel leaves it off.
    let r = show(&control, "autonomy-user-displays-on")?;
    check(
        "the switch asks before access turns on",
        r["userDisplaysConfirming"] == true && r["allowUserDisplays"] == false,
        r.to_string(),
    );
    let r = show(&control, "autonomy-user-displays-cancel")?;
    check(
        "Cancel leaves access off",
        r["userDisplaysConfirming"] == false && r["allowUserDisplays"] == false,
        r.to_string(),
    );
    // On after its Turn On: the main screen attaches, as a User Display.
    show(&control, "autonomy-user-displays-on")?;
    let r = show(&control, "autonomy-user-displays-confirm")?;
    check(
        "Turn On turns access on",
        r["allowUserDisplays"] == true && r["userDisplaysConfirming"] == false,
        r.to_string(),
    );
    let attached = use_main(&control)?;
    let Some(result) = attached.result.filter(|_| attached.error.is_none()) else {
        check(
            "useDisplay attaches the main screen",
            false,
            format!("{:?}", attached.error),
        );
        return Ok(());
    };
    check(
        "useDisplay attaches the main screen as a User Display",
        result["displayKind"] == "user" && result["isMain"] == true,
        result.to_string(),
    );
    let id = result["displayId"].as_u64().unwrap_or_default();

    // Window tools have no place on the user's own screen.
    for (method, params) in [
        ("placeWindow", json!({ "displayId": id, "windowId": 1 })),
        (
            "setDisposition",
            json!({ "displayId": id, "windowId": 1, "disposition": "keep" }),
        ),
        ("recordStart", json!({ "displayId": id })),
    ] {
        let r = control.send(method, params)?;
        check(
            &format!("{method} is refused on a User Display"),
            r.error.is_some(),
            format!("{:?}", r.error),
        );
    }

    check_unrestricted_confirm(&control)?;

    // Stop switches to Ask and leaves it on.
    show(&control, "autonomy-auto")?;
    show(&control, "autonomy-stop")?;
    let s = state(&control)?;
    check(
        "Stop switches to Ask and leaves No restrictions on",
        s["mode"] == "ask" && s["unrestricted"] == true,
        s.to_string(),
    );
    check(
        "the menu shows it on with no line about it ending",
        s["menu"]["unrestricted"] == true && s["menu"].get("unrestrictedEnded").is_none(),
        s["menu"].to_string(),
    );

    // Turning access off detaches the screen.
    show(&control, "autonomy-user-displays-off")?;
    let r = control.send("screenshot", json!({ "displayId": id }))?;
    check(
        "turning access off detaches the screen",
        r.error.is_some(),
        format!("{:?}", r.error),
    );
    drop(control);

    // A restart keeps it on.
    stop_test_app();
    start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
    let control = Control::connect()?;
    let s = state(&control)?;
    check(
        "a restart keeps No restrictions on",
        s["unrestricted"] == true,
        s.to_string(),
    );

    // Only its switch turns it off, at once and saved.
    let r = show(&control, "autonomy-unrestricted-off")?;
    check(
        "its switch turns it off at once",
        r["unrestricted"] == false && r["unrestrictedConfirming"] == false,
        r.to_string(),
    );
    check(
        "the store keeps it off",
        stored()["unrestricted"] == false,
        stored().to_string(),
    );
    Ok(())
}

/// No restrictions asks first, Cancel leaves it off, and confirming saves it on.
fn check_unrestricted_confirm(control: &Control) -> Result<()> {
    // No restrictions asks first, and Cancel leaves it off.
    let r = show(control, "autonomy-unrestricted-on")?;
    check(
        "No restrictions asks first and changes nothing yet",
        r["unrestrictedConfirming"] == true && r["unrestricted"] == false,
        r.to_string(),
    );
    let r = show(control, "autonomy-unrestricted-cancel")?;
    check(
        "Cancel leaves it off",
        r["unrestrictedConfirming"] == false && r["unrestricted"] == false,
        r.to_string(),
    );
    let refused = control.send(
        "debugShow",
        json!({ "surface": "autonomy-unrestricted-confirm" }),
    )?;
    check(
        "there is nothing to confirm without the question",
        refused.error.is_some(),
        format!("{:?}", refused.error),
    );
    show(control, "autonomy-unrestricted-on")?;
    let r = show(control, "autonomy-unrestricted-confirm")?;
    check(
        "confirming turns it on",
        r["unrestricted"] == true,
        r.to_string(),
    );
    let file = stored();
    check(
        "the store keeps it on",
        file["unrestricted"] == true && file.get("unrestrictedEnded").is_none(),
        file.to_string(),
    );
    Ok(())
}
