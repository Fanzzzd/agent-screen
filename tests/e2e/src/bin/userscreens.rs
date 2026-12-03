//! Agents on the user's screens (ADR 0032), with no input sent:
//!
//! - `useDisplay` answers `disabled` while "Allow agents on your screens"
//!   is off, and attaches to the main screen once it is on.
//! - On the User Display, window tools (`placeWindow`, `setDisposition`,
//!   `recordStart`) are refused.
//! - No restrictions turns on only after its confirmation; Cancel leaves it
//!   off. The e2e file never stores it on, and says it ended on a restart.
//!   `autonomy-lock` turns it off with the line saying why, and so does a
//!   restart of the app.
//! - Turning "Allow agents on your screens" off detaches the screen.
//!
//! Settings shows on the user's screen. No virtual display, no input.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e userscreens

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, autonomy_file, check, instance, json, put_back_autonomy, run,
    set_autonomy_file, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::Result;

const SESSION: &str = "e2e-userscreens";

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({
            "mode": "ask", "protected": [], "yoloEnded": null,
        }))?;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test());
        if let Ok(control) = Control::connect() {
            let _ = control.call(
                "debugShow",
                json!({ "surface": "autonomy-unrestricted-off" }),
            );
            let _ = control.call(
                "debugShow",
                json!({ "surface": "autonomy-user-displays-off" }),
            );
            let _ = control.call("debugShow", json!({ "surface": "setup-close" }));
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

fn stored() -> Value {
    autonomy_file()
        .ok()
        .and_then(|f| std::fs::read_to_string(f).ok())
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

    // On: the main screen attaches, as a User Display.
    let r = show(&control, "autonomy-user-displays-on")?;
    check(
        "the switch turns access on",
        r["allowUserDisplays"] == true,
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

    // No restrictions asks first, and Cancel leaves it off.
    let r = show(&control, "autonomy-unrestricted-on")?;
    check(
        "No restrictions asks first and changes nothing yet",
        r["unrestrictedConfirming"] == true && r["unrestricted"] == false,
        r.to_string(),
    );
    let r = show(&control, "autonomy-unrestricted-cancel")?;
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
    show(&control, "autonomy-unrestricted-on")?;
    let r = show(&control, "autonomy-unrestricted-confirm")?;
    check(
        "confirming turns it on",
        r["unrestricted"] == true,
        r.to_string(),
    );
    let file = stored();
    check(
        "the file never stores it on, and says a restart would end it",
        file.get("unrestricted").is_none() && file["unrestrictedEnded"] == "restarted",
        file.to_string(),
    );

    // A lock turns it off and says why.
    show(&control, "autonomy-lock")?;
    let s = state(&control)?;
    check(
        "a lock turns No restrictions off",
        s["unrestricted"] == false && s["unrestrictedEnded"] == "locked",
        s.to_string(),
    );
    check(
        "the menu says why it ended",
        s["menu"]["unrestrictedEnded"] == "No restrictions turned off when your Mac locked.",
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

    // A restart turns it off too.
    let control = Control::connect()?;
    show(&control, "autonomy-unrestricted-on")?;
    show(&control, "autonomy-unrestricted-confirm")?;
    drop(control);
    stop_test_app();
    start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
    let control = Control::connect()?;
    let s = state(&control)?;
    check(
        "a restart turns No restrictions off and says so",
        s["unrestricted"] == false && s["unrestrictedEnded"] == "restarted",
        s.to_string(),
    );
    Ok(())
}
