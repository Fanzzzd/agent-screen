//! Real Android phones through scrcpy-server, on each phone `adb devices`
//! lists, one at a time:
//!
//! - Opening the phone in the Viewer starts a scrcpy stream within 6 s.
//! - While the phone's Settings list scrolls, the Viewer gets at least
//!   20 frames a second (the screenshot path gave about 2).
//! - While the stream runs the Viewer sends pointer input as it happens,
//!   and an agent's scroll and key go through it and answer.
//! - Closing the Viewer stops the stream: no `adb forward` rule and no
//!   server process stay on the phone.
//!
//! It opens Settings on each phone, scrolls it, and presses Home. The
//! Viewer and the Phone Access Request card show on your screen for a
//! moment. No virtual display, nothing moves your pointer. Skips without a
//! connected Android phone.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e androidstream

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, check, f64_from_u64, instance, json, put_back_autonomy, run, set_autonomy_file,
    sh_lenient, skip, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::Result;
use serde_json::Value;

const SESSION: &str = "e2e-androidstream";

fn adb() -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    [
        format!("{home}/Library/Android/sdk/platform-tools/adb"),
        "/opt/homebrew/bin/adb".into(),
        "/usr/local/bin/adb".into(),
    ]
    .into_iter()
    .find(|p| std::path::Path::new(p).is_file())
}

fn serials(adb: &str) -> Vec<String> {
    sh_lenient(adb, &["devices"])
        .lines()
        .skip(1)
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let serial = parts.next()?;
            (parts.next() == Some("device")).then(|| serial.to_string())
        })
        .collect()
}

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        agent_screen_tests::e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    let Some(adb) = adb() else {
        skip("adb isn't installed");
    };
    let serials = serials(&adb);
    if serials.is_empty() {
        skip("no Android phone or emulator is connected");
    }
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({
            "mode": "ask", "protected": [],
        }))?;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")])
            .and_then(|()| serials.iter().try_for_each(|s| test(&adb, s)));
        stop_test_app();
        put_back_autonomy(before);
        result
    })
}

fn stream(control: &Control, id: &str) -> Result<(Value, bool)> {
    let phones = control.call("debugPhones", json!({}))?;
    Ok((
        phones["phoneStreams"][id].clone(),
        phones["phoneDirect"][id] == true,
    ))
}

fn frames(control: &Control, id: &str) -> Result<u64> {
    Ok(stream(control, id)?.0["frames"].as_u64().unwrap_or(0))
}

#[expect(clippy::too_many_lines, reason = "one linear scenario")]
fn test(adb: &str, serial: &str) -> Result<()> {
    let control = Control::connect()?;
    let id = format!("android:{serial}");
    // Discovery runs on its own clock; wait for the phone to show.
    let mut found = false;
    for _ in 0..40 {
        let phones = control.call("debugPhones", json!({}))?;
        if phones["phones"].to_string().contains(&format!("\"{id}\"")) {
            found = true;
            break;
        }
        sleep_ms(250);
    }
    if !check(&format!("{serial} is a connected phone"), found, "") {
        return Ok(());
    }

    let started = Instant::now();
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    let mut s = json!(null);
    let mut direct = false;
    while started.elapsed() < Duration::from_secs(6) {
        (s, direct) = stream(&control, &id)?;
        if s["transport"] == "scrcpy" && s["live"] == true {
            break;
        }
        sleep_ms(100);
    }
    let up = started.elapsed().as_millis();
    check(
        &format!("{serial}: the Viewer streams it through scrcpy ({up} ms)"),
        s["transport"] == "scrcpy" && s["live"] == true,
        s.to_string(),
    );
    check(
        &format!("{serial}: the Viewer sends pointer input as it happens"),
        direct,
        "",
    );

    // Frame rate while a list scrolls.
    let _ = sh_lenient(adb, &["-s", serial, "shell", "wm", "dismiss-keyguard"]);
    let _ = sh_lenient(
        adb,
        &[
            "-s",
            serial,
            "shell",
            "am",
            "start",
            "-a",
            "android.settings.SETTINGS",
        ],
    );
    sleep_ms(1500);
    let before = frames(&control, &id)?;
    let t = Instant::now();
    for i in 0..4 {
        let (a, b) = if i % 2 == 0 {
            ("1500", "700")
        } else {
            ("700", "1500")
        };
        let _ = sh_lenient(
            adb,
            &[
                "-s", serial, "shell", "input", "swipe", "500", a, "500", b, "600",
            ],
        );
    }
    let secs = t.elapsed().as_secs_f64();
    let fps = f64_from_u64(frames(&control, &id)? - before) / secs;
    check(
        &format!("{serial}: {fps:.0} frames a second while Settings scrolls"),
        fps >= 20.0,
        format!("over {secs:.1} s"),
    );

    // An agent's input goes through the stream.
    let asked = control.begin(
        "useDisplay",
        json!({ "sessionKey": SESSION, "client": "e2e", "phone": id, "title": "androidstream" }),
    )?;
    for _ in 0..50 {
        sleep_ms(100);
        if control.call("debugAnswerPhone", json!({ "allow": true }))?["answered"] == true {
            break;
        }
    }
    let attached = asked.wait()?;
    let handle = attached["displayId"].clone();
    let before = frames(&control, &id)?;
    let scrolled = control.send(
        "scroll",
        json!({ "displayId": handle, "x": 500, "y": 1100, "deltaX": 0, "deltaY": -5 }),
    )?;
    sleep_ms(300);
    let after = frames(&control, &id)?;
    check(
        &format!("{serial}: an agent's scroll answers and moves the picture"),
        scrolled.error.is_none() && after > before,
        format!("{:?}, frames {before} -> {after}", scrolled.error),
    );
    let home = control.send("key", json!({ "displayId": handle, "keys": "home" }))?;
    check(
        &format!("{serial}: an agent's key answers"),
        home.error.is_none(),
        format!("{:?}", home.error),
    );
    control
        .send("endDisplay", json!({ "displayId": handle }))
        .ok();

    // Closing the Viewer stops the stream and leaves nothing on the phone.
    control.call("debugShow", json!({ "surface": "collapse" }))?;
    let mut left = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let forwards = sh_lenient(adb, &["-s", serial, "forward", "--list"]);
        let ps = sh_lenient(adb, &["-s", serial, "shell", "ps", "-A", "-o", "ARGS"]);
        left = forwards
            .lines()
            .chain(ps.lines())
            .filter(|l| l.contains("scrcpy"))
            .collect::<Vec<_>>()
            .join("; ");
        if left.is_empty() && stream(&control, &id)?.0["transport"] != "scrcpy" {
            break;
        }
        sleep_ms(250);
    }
    check(
        &format!("{serial}: closing the Viewer leaves no forward or server on it"),
        left.is_empty(),
        left,
    );
    Ok(())
}
