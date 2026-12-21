//! A USB iPhone in Setup needed, and one iPhone seen both over USB and
//! through iPhone Mirroring (#378), on synthetic test phones, so no real
//! device is touched:
//!
//! - Opening a Setup needed USB iPhone in the Viewer, as a click on its
//!   Peek tile does, keeps the app running, and the Viewer shows it.
//! - `useDisplay` on it fails with what is missing, and the app lives.
//! - With iPhone Mirroring showing the same iPhone, Peek lists it once:
//!   Mirroring while USB is unavailable, then USB when ready.
//!   Agents still reach both, and each names the other as the same phone.
//! - A phone's Peek tile is narrower than a display's.
//! - Each iOS 27 setup screen (`phone-setup-<code>`) shows in the
//!   Viewer with its code and the buttons it owns.
//!
//! The Viewer and Peek show on your screen for a moment. No virtual
//! display, nothing moves your pointer.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e phonesetup

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, check, debug_pid, json, run_e2e_only, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::Result;

const USB: &str = "ios-usb:e2e-phonesetup";
const MIRRORING: &str = "ios-mirror:default";
const NOTE: &str = "USB control requires iOS 27 or later. Use iPhone Mirroring.";

fn main() -> ExitCode {
    run_e2e_only(|| {
        stop_test_app();
        let result = start_test_app(&[]).and_then(|()| test());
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
            "width": 1179, "height": 2556, "osVersion": if available { "iOS 27.1" } else { "iOS 26.1" },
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
        "the Viewer explains the USB version requirement for iOS 26",
        phones["viewerPhone"] == USB && phones["viewerSetupCode"] == "ios-usb-needs-27",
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
            .is_some_and(|e| e.message.contains("iOS 27"))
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
        "Peek lists the phone once, through iPhone Mirroring while USB is unavailable",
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
        "once USB is ready, Peek lists the USB entry instead",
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
    setup_screens(&control, &alive)?;
    check("the app is still running", alive(&control), String::new());
    Ok(())
}

/// A setup screen's code, and the Viewer buttons it must (`has`) or must
/// not (`lacks`) show.
struct Screen {
    code: &'static str,
    has: &'static [&'static str],
    lacks: &'static [&'static str],
}

const RECONNECT: &str = "setup-reconnect";

const SCREENS: &[Screen] = &[
    Screen {
        code: "ios-trust",
        has: &["setup-ios-ask-trust"],
        lacks: &[],
    },
    Screen {
        code: "ios-locked",
        has: &[],
        lacks: &[RECONNECT],
    },
    Screen {
        code: "ios-devmode",
        has: &["setup-ios-reveal-devmode"],
        lacks: &[],
    },
    Screen {
        code: "ios-ddi",
        has: &[],
        lacks: &[RECONNECT],
    },
    Screen {
        code: "ios-ddi-download",
        has: &[RECONNECT],
        lacks: &[],
    },
    Screen {
        code: "ios-ddi-hash",
        has: &[RECONNECT],
        lacks: &[],
    },
    Screen {
        code: "ios-ddi-tss-offline",
        has: &[RECONNECT],
        lacks: &[],
    },
    Screen {
        code: "ios-ddi-tss-rejected",
        has: &[RECONNECT],
        lacks: &[],
    },
    Screen {
        code: "ios-ddi-cache",
        has: &[RECONNECT],
        lacks: &[],
    },
    Screen {
        code: "ios-ddi-install",
        has: &[RECONNECT],
        lacks: &[],
    },
    Screen {
        code: "ios-ddi-xcode-loop",
        has: &[RECONNECT],
        lacks: &[],
    },
    Screen {
        code: "ios-no-services",
        has: &[],
        lacks: &[RECONNECT],
    },
    Screen {
        code: "ios-usb-lost",
        has: &[RECONNECT],
        lacks: &[],
    },
    Screen {
        code: "ios-usb-needs-27",
        has: &[],
        lacks: &[RECONNECT],
    },
];

fn has_control(phones: &Value, name: &str) -> bool {
    phones["viewerControls"]
        .as_object()
        .is_some_and(|controls| controls.contains_key(name))
}

/// Every iOS 27 setup screen, previewed on the Setup needed USB phone.
fn setup_screens(control: &Control, alive: &dyn Fn(&Control) -> bool) -> Result<()> {
    for screen in SCREENS {
        let code = screen.code;
        let surface = format!("phone-setup-{code}");
        let opened = control.call("debugShow", json!({ "surface": surface, "phoneId": USB }));
        sleep_ms(500);
        let phones = control.call("debugPhones", json!({}))?;
        check(
            &format!("{code}: previewing it keeps the app running"),
            opened.is_ok() && alive(control),
            format!("{opened:?}"),
        );
        check(
            &format!("{code}: the Viewer shows that setup code"),
            phones["viewerSetupCode"] == code,
            phones["viewerSetupCode"].to_string(),
        );
        for name in screen
            .has
            .iter()
            .chain(&["setup-copy-agent", "setup-details"])
        {
            check(
                &format!("{code}: offers {name}"),
                has_control(&phones, name),
                phones["viewerControls"].to_string(),
            );
        }
        check(
            &format!("{code}: technical details start collapsed"),
            !has_control(&phones, "setup-copy-details"),
            phones["viewerControls"].to_string(),
        );
        control.call(
            "debugPhoneViewerClick",
            json!({ "control": "setup-details" }),
        )?;
        sleep_ms(250);
        let expanded = control.call("debugPhones", json!({}))?;
        check(
            &format!("{code}: expanding details reveals the copy action"),
            has_control(&expanded, "setup-copy-details"),
            expanded["viewerControls"].to_string(),
        );
        for name in screen.lacks {
            check(
                &format!("{code}: never offers {name}"),
                !has_control(&phones, name),
                phones["viewerControls"].to_string(),
            );
        }
    }
    // Back to the plain Viewer, then closed: no preview left over.
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": USB }),
    )?;
    sleep_ms(500);
    control.call("debugShow", json!({ "surface": "collapse" }))?;
    Ok(())
}
