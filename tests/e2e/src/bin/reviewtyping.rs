//! The user keeps using their windows on a Disconnected display. An agent
//! leaves Field on its display and its connection closes; past the
//! Disconnect Grace the display is Disconnected. In the Viewer the user
//! clicks Field's text with a real click and types digits with real keys:
//! Field gets them. Keys an input method commits reach Field too, which
//! they never did on an ended display: the input method's part is played
//! by the script, through the view's own `NSTextInputClient` calls, as
//! `viewerime` does. Nothing takes the display over, as it has no session
//! to refuse.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e reviewtyping
//!
//! Makes 2 displays: the stage and Field's. A sign on your screen counts
//! down from 3 and says when you have the machine back: the click and the
//! keys are real, on the stage, out of your sight. Needs Field.app, which
//! the script builds.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Rect, check, e2e_eprintln, field_app, hid, instance, json, kill_ours, locked,
    on_screen, open_user_stage, our_binary, out, run, sign_step, skip, sleep_ms, start_test_app,
    stop_test_app, window_titled,
};
use anyhow::{Context, Result};
use serde_json::Value;

const KEY: &str = "reviewtyping";

fn main() -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    if locked() {
        skip(
            "the screen is locked, and this test clicks and types with the real pointer and keyboard",
        );
    }
    run(|| {
        let field = field_app()?;
        start_test_app(&[
            ("AGENTSCREEN_LANG", "en"),
            ("AGENTSCREEN_DISCONNECT_GRACE_MS", "800"),
        ])?;
        let result = test(&field);
        kill_ours(our_binary("Field"));
        stop_test_app();
        result
    })
}

fn test(field: &std::path::Path) -> Result<()> {
    kill_ours(our_binary("Field"));
    let saved = out().join("reviewtyping-field.txt");
    std::fs::remove_file(&saved).ok();
    // Field writes its text, first on its line, ten times a second.
    let text = || {
        std::fs::read_to_string(&saved)
            .unwrap_or_default()
            .split('\t')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let until = |want: &str| {
        for _ in 0..20 {
            if text() == want {
                break;
            }
            sleep_ms(100);
        }
        text()
    };

    let control = Control::connect()?;
    open_user_stage(&control)?;
    // The agent's own connection: closing it disconnects its session.
    let agent = Control::connect()?;
    let (width, height) = (900.0, 600.0);
    let display = agent.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Review typing", "width": width, "height": height }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    agent.call(
        "launchApp",
        json!({ "sessionKey": KEY, "displayId": id, "app": field.to_str(),
                "environment": { "FIELD_OUT": saved.to_str() } }),
    )?;
    sleep_ms(800);
    let window = window_titled(&agent, KEY, id, "Field")?;
    let number = |name: &str| window[name].as_f64().unwrap_or(0.0);
    // Field's content is 300 points high under its title bar, its text
    // view on top.
    let text_view = (
        number("x") + number("width") / 2.0,
        number("y") + number("height") - 300.0 + 100.0,
    );

    drop(agent);
    // Past the 800 ms grace and the sweep's pass.
    sleep_ms(1500);
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(1200);
    let viewer = || control.call("debugViewer", json!({})).unwrap_or_default();
    let shown = viewer();
    check(
        "the Viewer shows the display, Disconnected, with nobody in control",
        shown["display"].as_u64() == Some(id)
            && shown["ended"] == "disconnected"
            && shown["takeover"] == false,
        format!(
            "display {} ended {} takeover {}",
            shown["display"], shown["ended"], shown["takeover"]
        ),
    );
    let image: Rect = serde_json::from_value(shown["image"].clone()).context("image")?;
    let at = on_screen(image, (width, height), text_view.0, text_view.1);

    sign_step("a click on Field and typing 123 / 点 Field 并输入 123");
    hid(&["click", &at.0.to_string(), &at.1.to_string()])?;
    sleep_ms(500);
    hid(&["type", "123", "60"])?;
    let now = until("123");
    check(
        "real keys typed after a real click reach Field on the Disconnected display",
        now == "123",
        format!("{now:?}, typed with {}", viewer()["source"]),
    );

    // The input method composes and commits 你好, as pinyin does: Field
    // gets it as text.
    let input = |params: Value| control.call("debugViewerInput", params);
    input(json!({ "kind": "key", "code": 45, "characters": "n",
                  "source": "inputMethod", "ime": "mark:n" }))?;
    let routed = input(json!({ "kind": "key", "code": 36, "characters": "\r",
                               "source": "inputMethod", "ime": "insert:你好" }))
    .map_or_else(|e| e.to_string(), |r| r["route"].to_string());
    let now = until("123你好");
    check(
        "text the input method commits reaches Field on the Disconnected display",
        routed == "\"text\"" && now == "123你好",
        format!("{routed}: {now:?}"),
    );

    let after = viewer();
    check(
        "nothing took the display over, and it stays Disconnected",
        after["takeover"] == false && after["ended"] == "disconnected",
        format!("takeover {} ended {}", after["takeover"], after["ended"]),
    );
    Ok(())
}
