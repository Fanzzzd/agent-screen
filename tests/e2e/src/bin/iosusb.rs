//! Real USB iPhones through WebDriverAgent, on each iPhone `idevice_id -l`
//! lists that runs it, one at a time, while another `iproxy` holds the
//! first tunnel port (8101) as one left by an earlier run does:
//!
//! - Discovery lists the iPhone as ready, not in Setup needed.
//!   WebDriverAgent 16 keeps its connections open after each response, and
//!   a client that waits for the close never gets an answer.
//! - The `use_display` tool with the iPhone attaches it as a phone display,
//!   with a screenshot.
//! - The Viewer shows it, still ready.
//! - Ending the display and closing the Viewer stops the test app's
//!   tunnels and leaves the other `iproxy` running.
//!
//! It reads the iPhone's screen and taps nothing. The Viewer and the Phone
//! Access Request card show on your screen for a moment. No virtual
//! display, nothing moves your pointer. Skips without `iproxy`, or without
//! a connected iPhone that runs WebDriverAgent.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e iosusb

use std::collections::BTreeSet;
use std::net::{SocketAddr, TcpStream};
use std::process::{Child, ExitCode, Stdio};
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, McpClient, check, command, instance, json, put_back_autonomy, run, set_autonomy_file,
    sh_lenient, skip, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::Result;
use serde_json::Value;

/// The first port the app tries for a tunnel.
const FIRST_TUNNEL_PORT: u16 = 8101;
/// Outside the app's tunnel range (8101-8199), for the script's own check.
const CHECK_PORT: u16 = 18100;

fn installed(name: &str) -> Option<String> {
    [
        format!("/opt/homebrew/bin/{name}"),
        format!("/usr/local/bin/{name}"),
    ]
    .into_iter()
    .find(|p| std::path::Path::new(p).is_file())
}

fn tunnel(iproxy: &str, port: u16, udid: &str) -> Option<Child> {
    command(iproxy)
        .args([&format!("{port}:8100"), "-u", udid])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

fn stop(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok()
}

/// Whether WebDriverAgent answers on `udid`, asked through a tunnel of the
/// script's own with curl, which reads a response to its Content-Length.
fn runs_wda(iproxy: &str, udid: &str) -> bool {
    let Some(check) = tunnel(iproxy, CHECK_PORT, udid) else {
        return false;
    };
    let mut answer = String::new();
    for _ in 0..10 {
        sleep_ms(200);
        answer = sh_lenient(
            "/usr/bin/curl",
            &[
                "-s",
                "-m",
                "3",
                &format!("http://127.0.0.1:{CHECK_PORT}/status"),
            ],
        );
        if !answer.is_empty() {
            break;
        }
    }
    stop(check);
    serde_json::from_str::<Value>(&answer).is_ok_and(|v| v["value"]["ready"] == true)
}

/// The pids of every running `iproxy`.
fn tunnels() -> BTreeSet<String> {
    sh_lenient("/usr/bin/pgrep", &["-x", "iproxy"])
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    let (Some(iproxy), Some(idevice_id)) = (installed("iproxy"), installed("idevice_id")) else {
        skip("iproxy isn't installed (brew install libimobiledevice)");
    };
    let udids: Vec<String> = sh_lenient(&idevice_id, &["-l"])
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if udids.is_empty() {
        skip("no iPhone is connected over USB");
    }
    let ready: Vec<String> = udids
        .into_iter()
        .filter(|udid| runs_wda(&iproxy, udid))
        .collect();
    if ready.is_empty() {
        skip("no connected iPhone runs WebDriverAgent");
    }
    run(|| {
        stop_test_app();
        // Another iproxy on the first port the app tries: this one, unless
        // one an earlier run left already holds it.
        let holder = tunnel(&iproxy, FIRST_TUNNEL_PORT, &ready[0]);
        sleep_ms(400);
        let held = listening(FIRST_TUNNEL_PORT);
        let others = tunnels();
        let before = set_autonomy_file(&json!({
            "mode": "ask", "protected": [],
        }))?;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| {
            check(
                &format!("another iproxy holds port {FIRST_TUNNEL_PORT}"),
                held,
                "",
            );
            ready.iter().try_for_each(|udid| test(udid, &others))
        });
        stop_test_app();
        put_back_autonomy(before);
        check(
            &format!("the other iproxy still holds port {FIRST_TUNNEL_PORT}"),
            listening(FIRST_TUNNEL_PORT),
            "",
        );
        if let Some(holder) = holder {
            stop(holder);
        }
        result
    })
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

fn test(udid: &str, others: &BTreeSet<String>) -> Result<()> {
    let control = Control::connect()?;
    let id = format!("ios-usb:{udid}");
    // Discovery runs on its own clock, and keeps a failed probe's answer
    // for 30 s: the first answer for this iPhone is the one that counts.
    let mut entry = Value::Null;
    for _ in 0..60 {
        (entry, _) = phone(&control, &id)?;
        if !entry.is_null() {
            break;
        }
        sleep_ms(250);
    }
    if !check(
        &format!("{udid} is a connected phone"),
        !entry.is_null(),
        "",
    ) {
        return Ok(());
    }
    check(
        &format!("{udid}: discovery lists it ready, not in Setup needed"),
        entry["available"] == true,
        entry["statusNote"].to_string(),
    );

    // The tool as an agent calls it, the Allow on its card as the user's.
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
    let (entry, viewer) = phone(&control, &id)?;
    check(
        &format!("{udid}: the Viewer shows it, still ready"),
        viewer == id.as_str() && entry["available"] == true,
        format!("viewer {viewer}, note {}", entry["statusNote"]),
    );

    // Nothing uses or shows the iPhone any more: its tunnels stop.
    if let Some(handle) = handle {
        let _ = mcp.tool("end_display", json!({ "display_id": handle }));
    }
    mcp.close();
    control.call("debugShow", json!({ "surface": "collapse" }))?;
    let mut left = BTreeSet::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        left = tunnels().difference(others).cloned().collect();
        if left.is_empty() {
            break;
        }
        sleep_ms(250);
    }
    check(
        &format!("{udid}: ending the display and closing the Viewer stops its tunnels"),
        left.is_empty(),
        format!("iproxy still running: {left:?}"),
    );
    Ok(())
}
