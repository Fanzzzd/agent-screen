//! A USB iPhone in Setup needed, and one iPhone seen both over USB and
//! through iPhone Mirroring (#378), on synthetic test phones, so no real
//! device is touched:
//!
//! - Opening a Setup needed USB iPhone in the Viewer, as a click on its
//!   Peek tile does, keeps the app running, and the Viewer shows it.
//! - `useDisplay` on it fails with what is missing, and the app lives.
//! - With iPhone Mirroring showing the same iPhone, Peek lists it once:
//!   Mirroring while WebDriverAgent doesn't answer, USB once it does.
//!   Agents still reach both, and each names the other as the same phone.
//! - A phone's Peek tile is narrower than a display's.
//!
//! The Viewer and Peek show on your screen for a moment. No virtual
//! display, nothing moves your pointer.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e phonesetup

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, check, debug_pid, e2e_eprintln, instance, json, run, sleep_ms, start_test_app,
    stop_test_app,
};
use anyhow::Result;

const USB: &str = "ios-usb:e2e-phonesetup";
const MIRRORING: &str = "ios-mirror:default";
const NOTE: &str = "Connected via USB. Start WebDriverAgent on port 8100 (or set AGENTSCREEN_WDA_URL), or use iPhone Mirroring.";

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        stop_test_app();
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test());
        if let Ok(control) = Control::connect() {
            for id in [USB, MIRRORING] {
                control
                    .call("debugRemovePhone", json!({ "phoneId": id }))
                    .ok();
            }
        }
        stop_test_app();
        result
    })
}

fn usb(control: &Control, available: bool) -> Result<Value> {
    control.call(
        "debugRegisterPhone",
        json!({
            "phoneId": USB, "name": "E2E iPhone", "platform": "ios_usb",
            "width": 1179, "height": 2556, "osVersion": "iOS 26.1",
            "available": available,
            "statusNote": if available { None } else { Some(NOTE) },
        }),
    )
}

fn shown(phones: &Value) -> Vec<String> {
    phones["shown"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|v| v.as_str())
                .filter(|id| [USB, MIRRORING].contains(id))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let pid = debug_pid();
    let alive =
        |control: &Control| debug_pid() == pid && control.call("debugCard", json!({})).is_ok();

    // Setup needed: no WebDriverAgent, no stream, never a frame.
    let registered = usb(&control, false)?;
    let handle = registered["displayId"].as_u64().unwrap_or_default();
    check(
        "a Setup needed USB iPhone gets a display handle",
        handle >= 0x7E00_0000,
        registered.to_string(),
    );
    control.call("debugShow", json!({ "surface": "phone-peek" }))?;
    sleep_ms(800);
    let opened = control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": USB }),
    );
    // The Viewer springs open from the menu bar: let it settle.
    sleep_ms(1500);
    check(
        "opening a Setup needed USB iPhone in the Viewer keeps the app running",
        opened.is_ok() && alive(&control),
        format!("{opened:?}"),
    );
    let phones = control.call("debugPhones", json!({}))?;
    check(
        "the Viewer shows the Setup needed phone",
        phones["viewerPhone"] == USB,
        phones.to_string(),
    );

    // An agent asking for it hears what is missing.
    let reply = control.send(
        "useDisplay",
        json!({ "sessionKey": "e2e-phonesetup", "client": "e2e", "phone": USB }),
    )?;
    check(
        "useDisplay on a Setup needed phone says what is missing",
        reply
            .error
            .as_ref()
            .is_some_and(|e| e.message.contains("WebDriverAgent"))
            && alive(&control),
        format!("{:?}", reply.error),
    );

    // iPhone Mirroring shows the same iPhone: one tile.
    control.call(
        "debugRegisterPhone",
        json!({
            "phoneId": MIRRORING, "name": "iPhone Mirroring (E2E iPhone)",
            "platform": "iphone_mirroring", "width": 428, "height": 930,
            "available": true, "osVersion": null,
        }),
    )?;
    let phones = control.call("debugPhones", json!({}))?;
    check(
        "Peek lists the phone once, through iPhone Mirroring while WDA is off",
        shown(&phones) == [MIRRORING],
        phones.to_string(),
    );
    let same = |id: &str, other: &str| {
        phones["phones"].as_array().is_some_and(|l| {
            l.iter()
                .any(|p| p["phoneId"] == id && p["samePhoneAs"] == other)
        })
    };
    check(
        "agents still see both entries, each naming the other",
        same(USB, MIRRORING) && same(MIRRORING, USB),
        phones["phones"].to_string(),
    );
    usb(&control, true)?;
    let phones = control.call("debugPhones", json!({}))?;
    check(
        "once WebDriverAgent answers, Peek lists the USB entry instead",
        shown(&phones) == [USB],
        phones.to_string(),
    );

    // A portrait phone's tile is no display-wide slot.
    control.call("debugShow", json!({ "surface": "phone-peek" }))?;
    sleep_ms(600);
    let phones = control.call("debugPhones", json!({}))?;
    let tile = phones["peekTile"].as_f64().unwrap_or_default();
    let phone_tile = phones["peekPhoneTiles"][USB].as_f64().unwrap_or_default();
    check(
        "a phone's Peek tile is narrower than a display's",
        phone_tile > 0.0 && phone_tile < tile * 0.75,
        phones.to_string(),
    );
    check("the app is still running", alive(&control), String::new());
    Ok(())
}
