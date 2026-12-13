//! Real USB iPhones on iOS 27 and later, through the CoreDevice route (ADR
//! 0037), with no Xcode, WebDriverAgent or Camera prompt:
//!
//! - Discovery lists the phone with route `ios_coredevice`, and no
//!   WebDriverAgent runner starts.
//! - Opening the Viewer brings it up: available, tier `cd-hevc`, the
//!   pinned `27B52` Developer Disk Image mounted, live frames within 60 s.
//! - The streaming gate (`debugIosCd gate`, Viewer closed) decodes without
//!   errors into an `IOSurface`.
//! - Reopening the Viewer streams again, and a drag sent through the
//!   Viewer reaches the phone as touch events (`hid.sent` rises) without
//!   moving the Mac's real pointer.
//! - `use_display` attaches it as a phone display with a PNG screenshot,
//!   and `end_display` lets it go.
//! - Closing the Viewer drops the display lease within 20 s.
//! - Agent Screen spawns no `xcodebuild`, `xcrun`, `iproxy`, `brew`,
//!   `codesign` or `idevice_id`, and never touches CoreMediaIO or the
//!   Camera on this route.
//!
//! It swipes on the phone's screen for a moment. The Viewer and the Phone
//! Access Request card show on your screen. No virtual display, nothing
//! moves your pointer. Skips without a USB iPhone on iOS 27 or later.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e ioscd

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, McpClient, check, debug_pid, instance, json, out, put_back_autonomy, run,
    set_autonomy_file, sh, sh_lenient, skip, sleep_ms, start_test_app, stop_test_app, tool,
};
use anyhow::Result;
use serde_json::Value;

/// Programs the CoreDevice route must never spawn.
const FORBIDDEN: [&str; 6] = [
    "xcodebuild",
    "xcrun",
    "iproxy",
    "brew",
    "codesign",
    "idevice_id",
];

/// A CoreDevice iPhone as discovery lists it: Peek id and UDID.
struct Phone {
    id: String,
    udid: String,
}

fn coredevice_phones(control: &Control) -> Result<Vec<Phone>> {
    let phones = control.call("debugPhones", json!({}))?;
    Ok(phones["phones"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|p| p["route"] == "ios_coredevice")
                .filter_map(|p| {
                    let id = p["phoneId"].as_str()?.to_string();
                    let udid = p["serial"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| id.strip_prefix("ios-usb:"))?
                        .to_string();
                    Some(Phone { id, udid })
                })
                .collect()
        })
        .unwrap_or_default())
}

fn debug_phones(control: &Control) -> Result<Value> {
    control.call("debugPhones", json!({}))
}

fn entry(phones: &Value, id: &str) -> Value {
    phones["phones"]
        .as_array()
        .and_then(|list| list.iter().find(|p| p["phoneId"] == id))
        .cloned()
        .unwrap_or(Value::Null)
}

/// The session's counter `key` (`framesDecoded`, `hid.sent`, ...).
fn cd_count(phones: &Value, udid: &str, path: &[&str]) -> u64 {
    path.iter()
        .fold(&phones["coredevice"][udid], |v, key| &v[*key])
        .as_u64()
        .unwrap_or(0)
}

/// Poll `debugPhones` until `done` holds or `secs` pass.
fn wait_for(control: &Control, secs: u64, done: impl Fn(&Value) -> bool) -> Result<(bool, Value)> {
    let started = Instant::now();
    loop {
        let phones = debug_phones(control)?;
        if done(&phones) {
            return Ok((true, phones));
        }
        if started.elapsed() >= Duration::from_secs(secs) {
            return Ok((false, phones));
        }
        sleep_ms(250);
    }
}

/// Direct children of `pid` named like a forbidden program.
fn forbidden_children(pid: u32) -> Vec<String> {
    sh_lenient("ps", &["-axo", "ppid=,comm="])
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (ppid, comm) = line.split_once(char::is_whitespace)?;
            if ppid.trim().parse::<u32>().ok()? != pid {
                return None;
            }
            let name = comm.trim().rsplit('/').next()?.to_string();
            FORBIDDEN.contains(&name.as_str()).then_some(name)
        })
        .collect()
}

/// `exec:` ledger lines in the app's log that spawn a forbidden program.
///
/// Unlike `iosclean` (which simulates a Mac without Xcode), `ioscd` runs in the
/// normal developer environment where `ios_sim` legitimately discovers booted
/// iOS Simulators via `xcrun simctl`. Every other `xcrun` invocation (such as
/// `xcrun devicectl`) and all other forbidden tools remain disallowed.
fn forbidden_execs(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|line| {
            let rest = line.split_once("exec: ")?.1;
            let program = rest.split_whitespace().next()?;
            let name = program.rsplit('/').next()?;
            if name == "xcrun" && rest.contains("\"simctl\"") {
                return None;
            }
            FORBIDDEN.contains(&name).then(|| line.to_string())
        })
        .collect()
}

/// Log lines that show CoreMediaIO or Camera work.
fn camera_lines(log: &str) -> Vec<String> {
    log.lines()
        .filter(|l| l.contains("prepare_cmio") || l.contains("request_camera_access_once"))
        .map(String::from)
        .collect()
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
        .unwrap_or_else(|_| out().join("ioscd-app.log").display().to_string());
    // SAFETY: set before any thread starts.
    unsafe { std::env::set_var("E2E_LOG", &log) };
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({
            "mode": "ask", "protected": [],
        }))?;
        let mut skipped = false;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| {
            let control = Control::connect()?;
            let mut phones = Vec::new();
            for _ in 0..60 {
                phones = coredevice_phones(&control)?;
                if !phones.is_empty() {
                    break;
                }
                sleep_ms(250);
            }
            if phones.is_empty() {
                skipped = true;
                return Ok(());
            }
            let pointer = pointer_now()?;
            // A spawn anywhere in the run shows in the monitor, even one that
            // lives for less than a check's poll.
            let spawned = Arc::new(AtomicBool::new(false));
            let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let monitor = debug_pid().map(|pid| {
                let (stop, seen, spawned) = (stop.clone(), seen.clone(), spawned.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let found = forbidden_children(pid);
                        if !found.is_empty() {
                            spawned.store(true, Ordering::Relaxed);
                            seen.lock()
                                .expect("the monitor holds the lock only to extend it")
                                .extend(found);
                        }
                        sleep_ms(200);
                    }
                })
            });
            let mut outcome = Ok(());
            for phone in &phones {
                outcome = test(&control, phone);
                if outcome.is_err() {
                    break;
                }
            }
            stop.store(true, Ordering::Relaxed);
            if let Some(monitor) = monitor {
                monitor.join().ok();
            }
            check(
                "Agent Screen spawned no xcodebuild, xcrun, iproxy, brew, codesign or idevice_id",
                !spawned.load(Ordering::Relaxed),
                format!(
                    "{:?}",
                    seen.lock()
                        .expect("the monitor holds the lock only to extend it")
                ),
            );
            check(
                "the run left the real pointer where it was",
                pointer_now()? == pointer,
                format!("{pointer} -> {}", pointer_now().unwrap_or_default()),
            );
            outcome
        });
        // Read the log once the app has flushed it.
        stop_test_app();
        if !skipped {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            let execs = forbidden_execs(&text);
            check(
                "the app's log shows no forbidden exec: line",
                execs.is_empty(),
                format!("{execs:?}"),
            );
            let camera = camera_lines(&text);
            check(
                "the app's log shows no CoreMediaIO or Camera call on the CoreDevice route",
                camera.is_empty(),
                format!("{camera:?}"),
            );
        }
        put_back_autonomy(before);
        if skipped {
            skip("no USB iPhone on iOS 27 or later (route ios_coredevice) is connected");
        }
        result
    })
}

fn test(control: &Control, phone: &Phone) -> Result<()> {
    let (id, udid) = (phone.id.as_str(), phone.udid.as_str());
    let phones = debug_phones(control)?;
    let listed = entry(&phones, id);
    check(
        &format!("{udid}: discovery lists it on the CoreDevice route"),
        listed["route"] == "ios_coredevice",
        listed.to_string(),
    );
    let runners = &phones["wda"]["runners"][udid];
    check(
        &format!("{udid}: no WebDriverAgent runner is started"),
        runners.is_null() || runners["phase"] == "idle",
        runners.to_string(),
    );
    check_viewer(control, id, udid)?;
    check_gate(control, udid)?;
    check_drag(control, id, udid)?;
    check_attach(control, id, udid)?;

    // Closing the Viewer ends the display lease.
    control.call("debugShow", json!({ "surface": "collapse" }))?;
    let (off, phones) = wait_for(control, 20, |p| p["coredevice"][udid]["lease"] == "off")?;
    check(
        &format!("{udid}: closing the Viewer drops the display lease within 20 s"),
        off,
        phones["coredevice"][udid].to_string(),
    );
    Ok(())
}

/// Viewer: the stream comes up by itself, on the pinned disk image.
fn check_viewer(control: &Control, id: &str, udid: &str) -> Result<()> {
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    let started = Instant::now();
    let (up, phones) = wait_for(control, 60, |p| {
        entry(p, id)["available"] == true
            && p["phoneStreams"][id]["tier"] == "cd-hevc"
            && cd_count(p, udid, &["framesDecoded"]) > 0
    })?;
    let secs = started.elapsed().as_secs_f64();
    check(
        &format!("{udid}: the Viewer brings it up on the cd-hevc tier ({secs:.1} s)"),
        up,
        format!(
            "{} {} {}",
            entry(&phones, id)["statusNote"],
            phones["phoneStreams"][id],
            phones["coredevice"][udid]
        ),
    );
    check(
        &format!("{udid}: the pinned 27B52 Developer Disk Image is mounted"),
        phones["coredevice"][udid]["ddi"] == "27B52",
        phones["coredevice"][udid].to_string(),
    );
    let first = cd_count(&phones, udid, &["framesDecoded"]);
    sleep_ms(1500);
    let phones = debug_phones(control)?;
    let next = cd_count(&phones, udid, &["framesDecoded"]);
    check(
        &format!("{udid}: frames keep arriving ({first} -> {next})"),
        next > first,
        phones["coredevice"][udid].to_string(),
    );
    Ok(())
}

/// The gate owns the phone's display service: close the Viewer first.
fn check_gate(control: &Control, udid: &str) -> Result<()> {
    control.call("debugShow", json!({ "surface": "collapse" }))?;
    sleep_ms(1000);
    let gate = control.call(
        "debugIosCd",
        json!({ "op": "gate", "udid": udid, "seconds": 15, "noSwipe": true }),
    )?;
    check(
        &format!("{udid}: the gate decodes without errors"),
        gate["decode_errors"].as_u64() == Some(0) && gate["decoded_ok"].as_u64() > Some(0),
        format!(
            "decode_errors {}, decoded_ok {}",
            gate["decode_errors"], gate["decoded_ok"]
        ),
    );
    check(
        &format!("{udid}: the gate's frames are IOSurface-backed"),
        gate["dims"][2] == true,
        gate["dims"].to_string(),
    );
    Ok(())
}

/// Reopen: streams live again, and a drag reaches the phone.
fn check_drag(control: &Control, id: &str, udid: &str) -> Result<()> {
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    let (up, phones) = wait_for(control, 60, |p| {
        p["phoneStreams"][id]["tier"] == "cd-hevc" && cd_count(p, udid, &["framesDecoded"]) > 0
    })?;
    check(
        &format!("{udid}: reopening the Viewer streams live again"),
        up,
        phones["coredevice"][udid].to_string(),
    );
    let sent = cd_count(&phones, udid, &["hid", "sent"]);
    let pointer = pointer_now()?;
    let drag = control.call(
        "debugPhoneViewerPointer",
        json!({
            "op": "drag", "phoneId": id,
            "fromX": 0.60, "fromY": 0.50, "toX": 0.40, "toY": 0.50,
            "steps": 10, "intervalMs": 16,
        }),
    );
    check(
        &format!("{udid}: the Viewer takes a drag"),
        drag.is_ok(),
        format!("{drag:?}"),
    );
    let (moved, phones) = wait_for(control, 5, |p| cd_count(p, udid, &["hid", "sent"]) > sent)?;
    check(
        &format!(
            "{udid}: the drag reached the phone as touch events ({sent} -> {})",
            cd_count(&phones, udid, &["hid", "sent"])
        ),
        moved,
        phones["coredevice"][udid].to_string(),
    );
    check(
        &format!("{udid}: the drag left the Mac's real pointer where it was"),
        pointer_now()? == pointer,
        pointer,
    );
    Ok(())
}

/// An agent attaches it and reads its screen.
fn check_attach(control: &Control, id: &str, udid: &str) -> Result<()> {
    let mcp = McpClient::start(&[("E2E_CLIENT_NAME", "ioscd")])?;
    let asked = mcp.begin("use_display", json!({ "phone": id }))?;
    for _ in 0..100 {
        sleep_ms(100);
        if control.call("debugAnswerPhone", json!({ "allow": true }))?["answered"] == true {
            break;
        }
    }
    let attached = asked.wait()?;
    let handle = attached.display_id();
    check(
        &format!("{udid}: use_display attaches it as a phone display"),
        !attached.is_error && handle.is_some() && attached.get("display_kind") == "phone",
        attached.text(),
    );
    let picture = attached.image().unwrap_or_default();
    check(
        &format!(
            "{udid}: the reply carries a PNG screenshot ({} bytes)",
            picture.len()
        ),
        picture.len() > 1000 && picture.starts_with(b"\x89PNG"),
        "",
    );
    if let Some(handle) = handle {
        let ended = mcp.tool("end_display", json!({ "display_id": handle }))?;
        check(
            &format!("{udid}: end_display lets it go"),
            !ended.is_error,
            ended.text(),
        );
    }
    mcp.close();
    Ok(())
}

/// Where the real pointer is. Read through the tool directly: `hid` would
/// count as this script's own input.
fn pointer_now() -> Result<String> {
    sh(tool("hid")?, &["where"])
}
