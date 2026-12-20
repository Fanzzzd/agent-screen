//! A USB iPhone on iOS 27 or later (route `ios_coredevice`) unplugged and
//! plugged back in while an agent has it and the Viewer shows it:
//!
//! - `use_display` attaches it with a PNG screenshot.
//! - Unplugged: discovery stops calling it available, and a screenshot
//!   fails instead of answering from the dead connection.
//! - Plugged back in: the same phone display answers a screenshot again
//!   within 60 s with no Retry click, discovery calls it available, and the
//!   Viewer's live frames come back.
//!
//! You unplug and replug the cable when the script asks. The Viewer and the
//! Phone Access Request card show on your screen. Skips without such a
//! phone.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e iosreplug

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, McpClient, PhoneStep, check, instance, json, out, put_back_autonomy, run,
    set_autonomy_file, sh, skip, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::Result;
use serde_json::Value;

const WAIT_FOR_USER: Duration = Duration::from_secs(180);
const RECOVER: Duration = Duration::from_secs(60);

fn usb_iphone_present() -> Result<bool> {
    let devices = sh("ioreg", &["-p", "IOUSB", "-w0"])?;
    let count = devices
        .lines()
        .filter(|l| l.contains("-o iPhone@") || l.contains("-o iPad@"))
        .count();
    anyhow::ensure!(count <= 1, "connect only the iPhone under test");
    Ok(count == 1)
}

fn wait_usb(present: bool) -> Result<bool> {
    let started = Instant::now();
    while started.elapsed() < WAIT_FOR_USER {
        if usb_iphone_present()? == present {
            return Ok(true);
        }
        sleep_ms(250);
    }
    Ok(false)
}

fn entry(phones: &Value, id: &str) -> Value {
    phones["phones"]
        .as_array()
        .and_then(|list| list.iter().find(|p| p["phoneId"] == id))
        .cloned()
        .unwrap_or(Value::Null)
}

fn frames(phones: &Value, udid: &str) -> u64 {
    phones["coredevice"][udid]["framesDecoded"]
        .as_u64()
        .unwrap_or(0)
}

fn png(image: Option<Vec<u8>>) -> bool {
    image.is_some_and(|b| b.len() > 1000 && b.starts_with(b"\x89PNG"))
}

#[expect(
    clippy::print_stderr,
    reason = "a test script tells the person running it how to run it"
)]
fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    let log = std::env::var("E2E_LOG")
        .unwrap_or_else(|_| out().join("iosreplug-app.log").display().to_string());
    // SAFETY: set before any thread starts.
    unsafe { std::env::set_var("E2E_LOG", &log) };
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({ "mode": "ask", "protected": [] }))?;
        let mut skipped = false;
        let result = start_test_app(&[]).and_then(|()| {
            if !usb_iphone_present()? {
                PhoneStep::Connect(WAIT_FOR_USER).show();
                if !wait_usb(true)? {
                    skipped = true;
                    return Ok(());
                }
            }
            PhoneStep::Unlock(RECOVER).show();
            let control = Control::connect()?;
            let mut phone = None;
            let discovery = Instant::now();
            while discovery.elapsed() < RECOVER {
                let phones = control.call("debugPhones", json!({}))?;
                phone = phones["phones"].as_array().and_then(|list| {
                    list.iter()
                        .find(|p| p["route"] == "ios_coredevice")
                        .and_then(|p| {
                            let id = p["phoneId"].as_str()?.to_string();
                            let udid = id.strip_prefix("ios-usb:")?.to_string();
                            Some((id, udid))
                        })
                });
                if phone.is_some() {
                    break;
                }
                sleep_ms(250);
            }
            let Some((id, udid)) = phone else {
                skipped = true;
                return Ok(());
            };
            test(&control, &id, &udid)
        });
        stop_test_app();
        put_back_autonomy(before);
        if skipped {
            skip("no USB iPhone on iOS 27 or later (route ios_coredevice) is connected");
        }
        result
    })
}

fn test(control: &Control, id: &str, udid: &str) -> Result<()> {
    PhoneStep::CheckVideo.show();
    let mcp = McpClient::start(&[("E2E_CLIENT_NAME", "iosreplug")])?;
    let asked = mcp.begin("use_display", json!({ "phone": id }))?;
    for _ in 0..100 {
        sleep_ms(100);
        if control.call("debugAnswerPhone", json!({ "allow": true }))?["answered"] == true {
            break;
        }
    }
    let attached = asked.wait()?;
    let Some(handle) = attached.display_id() else {
        check("use_display attaches the phone", false, attached.text());
        return Ok(());
    };
    if !check(
        "use_display attaches it with a PNG screenshot",
        !attached.is_error && png(attached.image()),
        attached.text(),
    ) {
        return Ok(());
    }
    let result = check_connection(control, id, udid, &mcp, handle);
    let collapse = control.call("debugShow", json!({ "surface": "collapse" }));
    let ended = mcp.tool("end_display", json!({ "display_id": handle }))?;
    check("end_display lets it go", !ended.is_error, ended.text());
    mcp.close();
    collapse?;
    result
}

fn check_connection(
    control: &Control,
    id: &str,
    udid: &str,
    mcp: &McpClient,
    handle: u64,
) -> Result<()> {
    let shot = || {
        mcp.tool(
            "computer",
            json!({ "display_id": handle, "action": "screenshot" }),
        )
    };

    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    let live = wait_live(control, udid)?;
    if !check("the Viewer streams live frames before the unplug", live, "") {
        return Ok(());
    }
    PhoneStep::Unplug(WAIT_FOR_USER).show();
    if !wait_usb(false)? {
        check("the iPhone was unplugged", false, "timed out");
        return Ok(());
    }
    PhoneStep::Disconnected.show();
    let gone = shot()?;
    check(
        "unplugged: a screenshot fails instead of answering",
        gone.is_error && gone.image().is_none(),
        gone.text(),
    );
    let (unavailable, last) = wait_unavailable(control, id)?;
    check(
        "unplugged: discovery stops calling it available",
        unavailable,
        last.to_string(),
    );

    if !usb_iphone_present()? {
        PhoneStep::Reconnect(WAIT_FOR_USER).show();
        if !wait_usb(true)? {
            check("the iPhone was plugged back in", false, "timed out");
            return Ok(());
        }
    }
    PhoneStep::Recover.show();
    let replugged = Instant::now();
    let mut answered = None;
    let mut last_text = String::new();
    while replugged.elapsed() < RECOVER {
        let back = shot()?;
        if !back.is_error && png(back.image()) && replugged.elapsed() <= RECOVER {
            answered = Some(replugged.elapsed().as_secs_f64());
            break;
        }
        last_text = back.text().to_string();
        sleep_ms(1000);
    }
    check(
        &format!(
            "replugged: the same phone display answers a screenshot again ({:.1} s)",
            answered.unwrap_or(-1.0)
        ),
        answered.is_some(),
        last_text,
    );
    let (ready, streaming, last) = wait_streaming(control, id, udid, replugged)?;
    check(
        "replugged: discovery calls it available",
        ready,
        last.to_string(),
    );
    check(
        "replugged: the Viewer's live frames come back",
        streaming,
        last.to_string(),
    );
    if answered.is_some() && ready && streaming {
        PhoneStep::Restored.show();
    }
    Ok(())
}

/// Whether the Viewer shows live frames within [`RECOVER`].
fn wait_live(control: &Control, udid: &str) -> Result<bool> {
    let started = Instant::now();
    while started.elapsed() < RECOVER {
        let phones = control.call("debugPhones", json!({}))?;
        if frames(&phones, udid) > 0 {
            return Ok(true);
        }
        sleep_ms(250);
    }
    Ok(false)
}

/// Whether discovery stops calling `id` available within 12 s, and its
/// last entry.
fn wait_unavailable(control: &Control, id: &str) -> Result<(bool, Value)> {
    let started = Instant::now();
    let mut last = Value::Null;
    while started.elapsed() < Duration::from_secs(12) {
        let phones = control.call("debugPhones", json!({}))?;
        last = entry(&phones, id);
        if last.is_null() || last["available"] != true {
            return Ok((true, last));
        }
        sleep_ms(250);
    }
    Ok((false, last))
}

/// Within [`RECOVER`]: whether discovery calls `id` available, whether its
/// frames keep coming, and the last state seen.
fn wait_streaming(
    control: &Control,
    id: &str,
    udid: &str,
    started: Instant,
) -> Result<(bool, bool, Value)> {
    let mut ready = false;
    let mut streaming = false;
    let mut last = Value::Null;
    while started.elapsed() < RECOVER {
        let phones = control.call("debugPhones", json!({}))?;
        ready = entry(&phones, id)["available"] == true;
        let first = frames(&phones, udid);
        if ready && first > 0 {
            sleep_ms(1000);
            let next = control.call("debugPhones", json!({}))?;
            ready = entry(&next, id)["available"] == true;
            streaming = ready && frames(&next, udid) > first && started.elapsed() <= RECOVER;
            last = next["coredevice"][udid].clone();
            if streaming {
                break;
            }
        } else {
            last = json!({ "entry": entry(&phones, id), "cd": phones["coredevice"][udid] });
        }
        sleep_ms(500);
    }
    Ok((ready, streaming, last))
}
