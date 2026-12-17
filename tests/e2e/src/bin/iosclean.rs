//! The Clean-Customer Simulation: a phone on a Mac that has no
//! Xcode, no Homebrew and no developer tools, with only the app. The test
//! app starts with `AGENTSCREEN_NO_XCODE=1`, `DEVELOPER_DIR=/var/empty`,
//! `PATH=/usr/bin:/bin:/usr/sbin:/sbin` and an empty Developer Disk Image
//! cache, and `ps` plus the app's `exec:` ledger watch every program it
//! starts.
//!
//! Lane A, a USB iPhone on iOS 27 or later (route `ios_coredevice`):
//! discovery without any WebDriverAgent; the Viewer reuses a mounted image
//! or fetches `27B52` and streams `cd-hevc`; the gate holds
//! 45 fps with no decode errors and a HID p95 within 5 ms; a drag sent
//! through the Viewer reaches the phone; `use_display` screenshots it; the
//! display lease drops after the Viewer closes.
//!
//! Lane D, an Android phone or emulator: the bundled `adb` is the source
//! (none on `PATH`), and the Viewer streams through scrcpy within 6 s.
//!
//! Both lanes: no `xcodebuild`, `xcrun`, `iproxy`, `brew`, `codesign` or
//! `idevice_id` is ever started, nothing asks for the Camera, and the real
//! pointer stays where it was.
//!
//! The Viewer shows on your screen, and lane A swipes on the phone. No
//! virtual display, nothing moves your pointer. Lane A may download about
//! 20 MB from GitHub or jsDelivr. Skips when neither phone is connected.
//!
//! `--replace-ddi` also tests a fresh download and install on a provisioned phone.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e iosclean -- [--lane all|a|d] [--gate-seconds N] [--replace-ddi]

use parking_lot::Mutex;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, McpClient, PhoneStep, check, debug_pid, instance, json, put_back_autonomy, run,
    set_autonomy_file, sh, sh_lenient, skip, sleep_ms, start_test_app, stop_test_app, tool,
};
use anyhow::{Result, bail};
use serde_json::Value;

/// Programs a customer's Mac may not have, and so the app may not start.
const FORBIDDEN: [&str; 6] = [
    "xcodebuild",
    "xcrun",
    "iproxy",
    "brew",
    "codesign",
    "idevice_id",
];

/// The five files of the pinned 27B52 image.
const DDI_FILES: [&str; 5] = [
    "BuildManifest.plist",
    "Image.dmg",
    "Image.dmg.cryptex_info",
    "Image.dmg.root_hash",
    "Image.dmg.trustcache",
];

#[derive(Clone, Copy, PartialEq)]
enum Lane {
    All,
    A,
    D,
}

struct Options {
    lane: Lane,
    gate_seconds: u64,
    replace_ddi: bool,
}

fn options() -> Result<Options> {
    let mut lane = Lane::All;
    let mut gate_seconds = 30;
    let mut replace_ddi = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lane" => {
                lane = match args.next().as_deref() {
                    Some("all") => Lane::All,
                    Some("a") => Lane::A,
                    Some("d") => Lane::D,
                    other => bail!("--lane takes all, a or d, not {other:?}"),
                }
            }
            "--gate-seconds" => {
                gate_seconds = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|s| (5..=180).contains(s))
                    .ok_or_else(|| anyhow::anyhow!("--gate-seconds takes 5 to 180"))?;
            }
            "--replace-ddi" => replace_ddi = true,
            "--" => {}
            other => bail!("unknown argument {other}"),
        }
    }
    Ok(Options {
        lane,
        gate_seconds,
        replace_ddi,
    })
}

/// Removes the throwaway DDI cache however the run ends.
struct Cache(PathBuf);

impl Drop for Cache {
    fn drop(&mut self) {
        // A cache that is already gone is fine.
        fs_err::remove_dir_all(&self.0).ok();
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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
    let options = match options() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let pid = std::process::id();
    let cache = Cache(PathBuf::from(format!(
        "/tmp/as-clean-ddi-{pid}-{}",
        now_secs()
    )));
    let log = format!("/tmp/as-iosclean-{pid}.log");
    // SAFETY: set before any thread starts.
    unsafe { std::env::set_var("E2E_LOG", &log) };
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({
            "mode": "ask", "protected": [],
        }))?;
        let cache_dir = cache.0.display().to_string();
        let mut ran = Vec::new();
        let result = start_test_app(&[
            ("AGENTSCREEN_NO_XCODE", "1"),
            ("DEVELOPER_DIR", "/var/empty"),
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
            ("AGENTSCREEN_DDI_CACHE", &cache_dir),
        ])
        .and_then(|()| clean_run(&options, &cache.0, &mut ran));
        stop_test_app();
        let text = fs_err::read_to_string(&log).unwrap_or_default();
        if !ran.is_empty() {
            audit(&text, ran.contains(&Lane::A));
        }
        put_back_autonomy(before);
        if ran.is_empty() && result.is_ok() {
            skip("no USB iPhone on iOS 27 or later and no Android phone is connected");
        }
        result
    })
}

fn debug_phones(control: &Control) -> Result<Value> {
    control.call("debugPhones", json!({}))
}

/// Phones on `route` that discovery lists: (phone id, serial).
/// `ios_coredevice` phones start unavailable before first open (discovery only
/// reads; DDI mounts when the Viewer opens), so do not require `available` here.
fn phones_on(phones: &Value, route: &str) -> Vec<(String, String)> {
    phones["phones"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter(|p| {
                    p["route"] == route && (route == "ios_coredevice" || p["available"] != false)
                })
                .filter_map(|p| {
                    let id = p["phoneId"].as_str()?.to_string();
                    let serial = p["serial"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .or_else(|| id.split_once(':').map(|(_, s)| s.to_string()))?;
                    Some((id, serial))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn pointer_now() -> Result<String> {
    sh(tool("hid")?, &["where"])
}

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
        sleep_ms(200);
    }
}

fn cd_count(phones: &Value, udid: &str, path: &[&str]) -> u64 {
    path.iter()
        .fold(&phones["coredevice"][udid], |v, key| &v[*key])
        .as_u64()
        .unwrap_or(0)
}

/// Direct children of the app named like a forbidden program.
fn forbidden_children(pid: u32) -> Vec<String> {
    sh_lenient("ps", &["-axo", "ppid=,comm="])
        .lines()
        .filter_map(|line| {
            let (ppid, comm) = line.trim().split_once(char::is_whitespace)?;
            if ppid.trim().parse::<u32>().ok()? != pid {
                return None;
            }
            let name = comm.trim().rsplit('/').next()?.to_string();
            FORBIDDEN.contains(&name.as_str()).then_some(name)
        })
        .collect()
}

/// Both lanes, under the child watch and the pointer check. `ran` gets the
/// lanes that had a phone.
fn clean_run(options: &Options, cache: &std::path::Path, ran: &mut Vec<Lane>) -> Result<()> {
    let control = Control::connect()?;
    // Discovery runs on its own clock; give it time to list the phones.
    let mut phones = debug_phones(&control)?;
    for _ in 0..60 {
        if !phones_on(&phones, "ios_coredevice").is_empty() || !phones_on(&phones, "adb").is_empty()
        {
            break;
        }
        sleep_ms(250);
        phones = debug_phones(&control)?;
    }
    let ios = phones_on(&phones, "ios_coredevice");
    let android = phones_on(&phones, "adb");
    let want_a = options.lane != Lane::D && !ios.is_empty();
    let want_d = options.lane != Lane::A && !android.is_empty();
    if !want_a && !want_d {
        return Ok(());
    }

    let pointer = pointer_now()?;
    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let monitor = debug_pid().map(|pid| {
        let (stop, seen) = (stop.clone(), seen.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let found = forbidden_children(pid);
                if !found.is_empty() {
                    seen.lock().extend(found);
                }
                sleep_ms(200);
            }
        })
    });

    let mut outcome = Ok(());
    if want_a {
        ran.push(Lane::A);
        for (id, udid) in &ios {
            outcome = lane_a(&control, options, cache, id, udid);
            if outcome.is_err() {
                break;
            }
        }
    }
    if want_d && outcome.is_ok() {
        ran.push(Lane::D);
        for (id, serial) in &android {
            outcome = lane_d(&control, id, serial);
            if outcome.is_err() {
                break;
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    if let Some(monitor) = monitor {
        monitor.join().ok();
    }
    let found = seen.lock().clone();
    check(
        "no forbidden child process ever ran under the app",
        found.is_empty(),
        format!("{found:?}"),
    );
    let after = pointer_now()?;
    check(
        "the run left the real pointer where it was",
        after == pointer,
        format!("{pointer} -> {after}"),
    );
    outcome
}

fn lane_a(
    control: &Control,
    options: &Options,
    cache: &std::path::Path,
    id: &str,
    udid: &str,
) -> Result<()> {
    let tag = format!("A {udid}");
    // A1: found on the CoreDevice route, with no WebDriverAgent.
    let phones = debug_phones(control)?;
    let runners = &phones["wda"]["runners"][udid];
    check(
        &format!("{tag}: A1 discovery lists it, no WebDriverAgent started"),
        runners.is_null() || runners["phase"] == "idle",
        runners.to_string(),
    );
    PhoneStep::Video.show();
    lane_a_ddi(control, cache, &tag, id, udid, options.replace_ddi)?;
    PhoneStep::Gesture.show();
    lane_a_gate(control, options, &tag, udid)?;
    lane_a_drag(control, &tag, id, udid)?;
    PhoneStep::Snapshot.show();
    lane_a_attach(control, &tag, id)?;
    PhoneStep::Release.show();

    // A11: the lease follows the Viewer.
    control.call("debugShow", json!({ "surface": "collapse" }))?;
    sleep_ms(18_000);
    let phones = debug_phones(control)?;
    check(
        &format!("{tag}: A11 the display lease is off 18 s after the Viewer closed"),
        phones["coredevice"][udid]["lease"] == "off",
        phones["coredevice"][udid].to_string(),
    );
    Ok(())
}

/// A2, A3: the Viewer streams with a mounted image and an initially empty cache.
fn lane_a_ddi(
    control: &Control,
    cache: &std::path::Path,
    tag: &str,
    id: &str,
    udid: &str,
    replace_ddi: bool,
) -> Result<()> {
    check(
        &format!("{tag}: the DDI cache starts empty"),
        !cache.join("27B52").exists(),
        cache.display().to_string(),
    );
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    let started = Instant::now();
    let (up, phones) = wait_for(control, 60, |p| {
        p["phones"].as_array().is_some_and(|l| {
            l.iter()
                .any(|e| e["phoneId"] == id && e["available"] == true)
        }) && p["phoneStreams"][id]["tier"] == "cd-hevc"
            && cd_count(p, udid, &["framesDecoded"]) > 0
    })?;
    check(
        &format!(
            "{tag}: A2 the Viewer streams cd-hevc ({:.1} s)",
            started.elapsed().as_secs_f64()
        ),
        up,
        format!(
            "{} {}",
            phones["phoneStreams"][id], phones["coredevice"][udid]
        ),
    );
    let mounted = check(
        &format!("{tag}: A3 the 27B52 image is mounted"),
        phones["coredevice"][udid]["ddi"] == "27B52",
        phones["coredevice"][udid].to_string(),
    );
    if !up || !mounted {
        bail!("the Viewer did not start with a compatible DDI");
    }
    if !cache.join("27B52").exists() {
        if !replace_ddi {
            agent_screen_tests::e2e_println!(
                "{tag}: A3 reused mounted DDI. Fresh download and install not tested (use --replace-ddi)."
            );
            return Ok(());
        }
        control.call("debugShow", json!({ "surface": "collapse" }))?;
        sleep_ms(500);
        let mount = control.call(
            "debugIosCd",
            json!({ "op": "mount", "udid": udid, "force": true }),
        )?;
        check(
            &format!("{tag}: A3 forced fresh DDI download & mount into empty cache"),
            mount["installedFresh"] == true,
            mount.to_string(),
        );
    }
    let missing: Vec<_> = DDI_FILES
        .iter()
        .copied()
        .filter(|f| !cache.join("27B52").join(f).is_file())
        .collect();
    check(
        &format!("{tag}: A3 all five pinned files were fetched into the cache"),
        missing.is_empty(),
        format!("missing {missing:?}"),
    );
    Ok(())
}

/// A4: the gate, with the Viewer closed so it owns the display service.
fn lane_a_gate(control: &Control, options: &Options, tag: &str, udid: &str) -> Result<()> {
    control.call("debugShow", json!({ "surface": "collapse" }))?;
    sleep_ms(1000);
    let gate = control.call(
        "debugIosCd",
        json!({
            "op": "gate", "udid": udid,
            "seconds": options.gate_seconds, "noSwipe": false,
        }),
    )?;
    let fps = gate["fps_median"].as_f64().unwrap_or(0.0);
    let p95 = gate["hid_send_p95_ms"].as_f64().unwrap_or(f64::MAX);
    check(
        &format!("{tag}: A4 median {fps:.0} fps is at least 45"),
        fps >= 45.0,
        gate.to_string(),
    );
    check(
        &format!("{tag}: A4 no decode errors"),
        gate["decode_errors"].as_u64() == Some(0),
        gate["decode_errors"].to_string(),
    );
    check(
        &format!("{tag}: A4 HID send p95 {p95:.1} ms is within 5 ms"),
        p95 <= 5.0,
        gate["hid_send_p95_ms"].to_string(),
    );
    Ok(())
}

/// A5: a drag through the Viewer.
fn lane_a_drag(control: &Control, tag: &str, id: &str, udid: &str) -> Result<()> {
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    let (live, phones) = wait_for(control, 60, |p| {
        p["phoneStreams"][id]["tier"] == "cd-hevc" && cd_count(p, udid, &["framesDecoded"]) > 0
    })?;
    check(
        &format!("{tag}: A5 reopening the Viewer streams again"),
        live,
        phones["coredevice"][udid].to_string(),
    );
    let sent = cd_count(&phones, udid, &["hid", "sent"]);
    let drag = control.call(
        "debugPhoneViewerPointer",
        json!({
            "op": "drag", "phoneId": id,
            "fromX": 0.80, "fromY": 0.50, "toX": 0.20, "toY": 0.50,
            "steps": 60, "intervalMs": 16,
        }),
    );
    check(
        &format!("{tag}: A5 the Viewer takes the drag"),
        drag.is_ok(),
        format!("{drag:?}"),
    );
    let (sent_up, phones) = wait_for(control, 5, |p| {
        cd_count(p, udid, &["hid", "sent"]) >= sent + 62
    })?;
    check(
        &format!(
            "{tag}: A5 the drag sent at least 62 touch events ({sent} -> {})",
            cd_count(&phones, udid, &["hid", "sent"])
        ),
        sent_up,
        phones["coredevice"][udid].to_string(),
    );
    Ok(())
}

/// A9: an agent attaches it and reads the screen.
fn lane_a_attach(control: &Control, tag: &str, id: &str) -> Result<()> {
    let mcp = McpClient::start(&[("E2E_CLIENT_NAME", "iosclean")])?;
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
        &format!("{tag}: A9 use_display attaches it as a phone display"),
        !attached.is_error && handle.is_some() && attached.get("display_kind") == "phone",
        attached.text(),
    );
    if let Some(handle) = handle {
        let shot = mcp.tool(
            "computer",
            json!({ "display_id": handle, "action": "screenshot" }),
        )?;
        let picture = shot.image().unwrap_or_default();
        check(
            &format!(
                "{tag}: A9 the screenshot is a PNG ({} bytes)",
                picture.len()
            ),
            !shot.is_error && picture.len() > 1000 && picture.starts_with(b"\x89PNG"),
            shot.text(),
        );
        let ended = mcp.tool("end_display", json!({ "display_id": handle }))?;
        check(
            &format!("{tag}: A9 end_display lets it go"),
            !ended.is_error,
            ended.text(),
        );
    }
    mcp.close();
    Ok(())
}

fn lane_d(control: &Control, id: &str, serial: &str) -> Result<()> {
    let tag = format!("D {serial}");
    let phones = debug_phones(control)?;
    // The Dev bundle built by cargo reports `dev_target`; a release bundle
    // reports `bundled`. Either is the app's own copy, never the Mac's.
    check(
        &format!("{tag}: the app's own adb is the source, with none on PATH"),
        phones["adbSource"] == "bundled" || phones["adbSource"] == "dev_target",
        phones["adbSource"].to_string(),
    );
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    let started = Instant::now();
    let (up, phones) = wait_for(control, 6, |p| {
        p["phoneStreams"][id]["tier"] == "scrcpy" && p["phoneStreams"][id]["live"] == true
    })?;
    check(
        &format!(
            "{tag}: the Viewer streams through scrcpy ({} ms)",
            started.elapsed().as_millis()
        ),
        up,
        phones["phoneStreams"][id].to_string(),
    );
    check(
        &format!("{tag}: the Viewer sends pointer input as it happens"),
        phones["phoneDirect"][id] == true,
        phones["phoneDirect"].to_string(),
    );
    control.call("debugShow", json!({ "surface": "collapse" }))?;
    let (gone, phones) = wait_for(control, 10, |p| {
        p["phoneStreams"][id].is_null() || p["phoneStreams"][id]["live"] != true
    })?;
    check(
        &format!("{tag}: closing the Viewer ends the stream"),
        gone,
        phones["phoneStreams"][id].to_string(),
    );
    Ok(())
}

/// What the app's own log says about the whole run.
#[expect(
    clippy::print_stdout,
    reason = "a test script shows the log's warnings to the person running it"
)]
fn audit(log: &str, ios: bool) {
    let execs: Vec<&str> = log
        .lines()
        .filter(|line| {
            line.split_once("exec: ")
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .and_then(|program| program.rsplit('/').next())
                .is_some_and(|name| FORBIDDEN.contains(&name))
        })
        .collect();
    check(
        "the log's exec: ledger has no xcodebuild, xcrun, iproxy, brew, codesign or idevice_id",
        execs.is_empty(),
        format!("{execs:?}"),
    );
    let camera: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("prepare_cmio") || l.contains("request_camera_access_once"))
        .collect();
    check(
        "the log shows no CoreMediaIO or Camera request",
        camera.is_empty() || !ios,
        format!("{camera:?}"),
    );
    if ios {
        let wda: Vec<&str> = log
            .lines()
            .filter(|l| l.contains("/wda/") || l.contains("wda: ") || l.contains("WebDriverAgent"))
            .collect();
        check(
            "the log shows no WebDriverAgent probe or start on the CoreDevice route",
            wda.is_empty(),
            format!("{wda:?}"),
        );
    }
    let noisy: Vec<&str> = log
        .lines()
        .filter(|l| l.starts_with("Agent Screen WARN") || l.starts_with("Agent Screen ERROR"))
        .collect();
    if !noisy.is_empty() {
        println!("log: {} WARN/ERROR lines, for a look:", noisy.len());
        for line in noisy.iter().take(40) {
            println!("  {line}");
        }
    }
}
