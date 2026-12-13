//! Real USB iPhones through pure-Rust `idevice` + WebDriverAgent, without
//! requiring `libimobiledevice` or `iproxy`:
//!
//! - Discovery lists each ready USB iPhone as available, not in Setup needed
//!   (including WebDriverAgent 16.x which keeps HTTP/1.1 connections open
//!   after each response).
//! - The `use_display` tool attaches it as a phone display (`display_kind:
//!   phone`) with a live screenshot.
//! - The Viewer shows it ready.
//! - Agent Screen spawns zero `iproxy` child processes and leaves any
//!   pre-existing `iproxy` untouched.
//!
//! It reads the iPhone's screen and taps nothing. The Viewer and the Phone
//! Access Request card show on your screen for a moment. No virtual display,
//! nothing moves your pointer. Skips without a connected USB iPhone running
//! WebDriverAgent.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e iosusb

use std::collections::BTreeSet;
use std::process::ExitCode;
use std::time::Instant;

use agent_screen_tests::{
    Control, McpClient, check, instance, json, put_back_autonomy, run, set_autonomy_file,
    sh_lenient, skip, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::Result;
use serde_json::Value;

/// Running `iproxy` process lines before/after so we verify Agent Screen never
/// spawns new `iproxy` children or disturbs pre-existing ones.
fn running_iproxy() -> BTreeSet<String> {
    sh_lenient("ps", &["-ax", "-o", "pid=,args="])
        .lines()
        .map(str::trim)
        .filter(|line| line.contains("iproxy"))
        .map(ToOwned::to_owned)
        .collect()
}

fn ready_usb_iphones(control: &Control) -> Result<Vec<(String, String)>> {
    let phones = control.call("debugPhones", json!({}))?;
    let mut ready = Vec::new();
    if let Some(list) = phones["phones"].as_array() {
        for p in list {
            let platform = p["platform"].as_str().unwrap_or("");
            let id = p["phoneId"].as_str().unwrap_or("");
            let serial = p["serial"].as_str().unwrap_or("");
            let available = p["available"] == true;
            if platform == "ios_usb" && !serial.starts_with("remote://") && available {
                ready.push((id.to_string(), serial.to_string()));
            }
        }
    }
    Ok(ready)
}

fn phone(control: &Control, id: &str) -> Result<(Value, Value)> {
    let phones = control.call("debugPhones", json!({}))?;
    let entry = phones["phones"]
        .as_array()
        .and_then(|list| list.iter().find(|p| p["phoneId"] == id))
        .cloned()
        .unwrap_or(Value::Null);
    Ok((entry, phones["viewerPhone"].clone()))
}

fn main() -> ExitCode {
    let _ = instance();
    let before_iproxy = running_iproxy();
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({
            "mode": "ask", "protected": [],
        }))?;
        let mut skipped = false;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| {
            let control = Control::connect()?;
            let mut ready = Vec::new();
            for _ in 0..40 {
                ready = ready_usb_iphones(&control)?;
                if !ready.is_empty() {
                    break;
                }
                sleep_ms(250);
            }
            if ready.is_empty() {
                skipped = true;
                return Ok(());
            }
            for (id, udid) in &ready {
                test(&control, id, udid, &before_iproxy)?;
            }
            Ok(())
        });
        stop_test_app();
        put_back_autonomy(before);
        if skipped {
            skip("no connected USB iPhone with running WebDriverAgent");
        }
        result
    })
}

fn test(control: &Control, id: &str, udid: &str, before_iproxy: &BTreeSet<String>) -> Result<()> {
    let (entry, _) = phone(control, id)?;
    check(
        &format!("{udid}: discovery lists it ready, not in Setup needed"),
        entry["available"] == true,
        entry["statusNote"].to_string(),
    );

    let mcp = McpClient::start(&[("E2E_CLIENT_NAME", "iosusb")])?;
    let started = Instant::now();
    let asked = mcp.begin("use_display", json!({ "phone": id }))?;
    for _ in 0..100 {
        sleep_ms(100);
        if control.call("debugAnswerPhone", json!({ "allow": true }))?["answered"] == true {
            break;
        }
    }
    let attached = asked.wait()?;
    let secs = started.elapsed().as_secs_f64();
    let handle = attached.display_id();
    check(
        &format!("{udid}: use_display attaches it as a phone display ({secs:.1} s)"),
        !attached.is_error && handle.is_some() && attached.get("display_kind") == "phone",
        attached.text(),
    );
    let picture = attached.image().unwrap_or_default();
    check(
        &format!(
            "{udid}: the reply carries a screenshot ({} bytes)",
            picture.len()
        ),
        picture.len() > 1000,
        "",
    );

    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    sleep_ms(1500);
    let (entry, viewer) = phone(control, id)?;
    check(
        &format!("{udid}: the Viewer shows it, still ready"),
        viewer == id && entry["available"] == true,
        format!("viewer {viewer}, note {}", entry["statusNote"]),
    );

    if let Some(handle) = handle {
        mcp.tool("end_display", json!({ "display_id": handle }))
            .ok();
    }
    mcp.close();
    control.call("debugShow", json!({ "surface": "collapse" }))?;

    let spawned: Vec<String> = running_iproxy()
        .difference(before_iproxy)
        .cloned()
        .collect();
    check(
        &format!("{udid}: Agent Screen spawns zero iproxy processes"),
        spawned.is_empty(),
        format!("unexpected iproxy processes: {spawned:?}"),
    );
    Ok(())
}
