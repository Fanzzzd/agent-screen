//! Phones stay out of Peek and agent lists until the user adds them. Real
//! discovery runs against a stand-in `adb` (`fixtures/adb`), so no device or
//! network is touched:
//!
//! - `useDisplay` lists no phone the user hasn't added, and refusing the
//!   Add & Allow card leaves none added and names none to the agent.
//! - Add & Allow adds the one phone and attaches it.
//! - A phone the user adds from Add Device while the card waits still
//!   attaches when they press Add & Allow.
//! - A phone stays on offer while the card waits through background scans.
//! - Another device at the address of the phone on the card voids the card.
//! - A device swapped between a scan's listing and its identity read is not
//!   offered under the old one's name.
//! - Switching the connection ends the session on the old one.
//! - USB and network routes with one hardware serial are one device.
//! - Removing the phone ends the session, and its old handle stays dead
//!   after the phone is added again.
//!
//! The cards show on your screen for a moment. No virtual display, nothing
//! moves your pointer.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e phoneadd

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use agent_screen_tests::control::Reply;
use agent_screen_tests::{
    Control, check, json, put_back_autonomy, root, run_e2e_only, set_autonomy_file, sleep_ms,
    start_test_app, stop_test_app, within_every, write_picture,
};
use anyhow::{Context, Result};
use serde_json::Value;

const USB: &str = "android:E2EPIXEL9";
const LAN: &str = "android:192.168.254.42:5555";
const OTHER: &str = "android:E2EGALAXY";
const EMULATOR: &str = "android:emulator-5554";

fn main() -> ExitCode {
    run_e2e_only(|| {
        let dir = std::env::temp_dir().join(format!("agentscreen-phoneadd-{}", std::process::id()));
        fs_err::create_dir_all(dir.join("devices"))?;
        fs_err::create_dir_all(dir.join("swap"))?;
        write_picture(&dir.join("screen.png"))?;
        plug(&dir, USB, "PIXEL9HW", "Pixel_9")?;
        plug(&dir, LAN, "PIXEL9HW", "Pixel_9")?;
        plug(&dir, OTHER, "GALAXYHW", "Galaxy_S25")?;

        stop_test_app();
        let before = set_autonomy_file(&json!({ "mode": "ask", "protected": [] }))?;
        let adb_daemon = FakeAdbDaemon::start()?;
        let adb_port = adb_daemon.port.to_string();
        let adb_socket = format!("tcp:127.0.0.1:{}", adb_daemon.port);
        let adb = root().join("tests/e2e/fixtures/adb/adb");
        let result = start_test_app(&[
            ("ADB", &adb.to_string_lossy()),
            ("FAKE_ADB_DIR", &dir.to_string_lossy()),
            ("ADB_SERVER_SOCKET", &adb_socket),
            ("ANDROID_ADB_SERVER_PORT", &adb_port),
            ("ANDROID_ADB_SERVER_SOCKET", &adb_socket),
        ])
        .and_then(|()| test(&dir));
        if let Ok(control) = Control::connect() {
            control
                .call("debugShow", json!({ "surface": "collapse" }))
                .ok();
            for phone in [USB, LAN, OTHER, EMULATOR] {
                show(&control, "add-device-drop", phone).ok();
            }
            control
                .call("debugShow", json!({ "surface": "add-device-close" }))
                .ok();
        }
        stop_test_app();
        drop(adb_daemon);
        put_back_autonomy(before);
        fs_err::remove_dir_all(&dir).ok();
        result
    })
}

/// Stand-in ADB daemon socket so production's fail-closed `host:track-devices`
/// daemon anchor stays pinned while the shell `fixtures/adb/adb` script runs.
struct FakeAdbDaemon {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeAdbDaemon {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").context("bind fake ADB daemon")?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let mut held = Vec::new();
            while !stop_bg.load(Ordering::Acquire) {
                let Ok((mut conn, _)) = listener.accept() else {
                    break;
                };
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                conn.set_read_timeout(Some(Duration::from_secs(2))).ok();
                let mut len_hex = [0u8; 4];
                if conn.read_exact(&mut len_hex).is_err() {
                    continue;
                }
                let Some(len) = std::str::from_utf8(&len_hex)
                    .ok()
                    .and_then(|s| usize::from_str_radix(s, 16).ok())
                    .filter(|&n| n <= 4096)
                else {
                    continue;
                };
                let mut payload = vec![0u8; len];
                if conn.read_exact(&mut payload).is_err() {
                    continue;
                }
                if payload == b"host:track-devices" && conn.write_all(b"OKAY").is_ok() {
                    held.push(conn);
                }
            }
            for conn in held {
                conn.shutdown(Shutdown::Both).ok();
            }
        });
        Ok(Self {
            port,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for FakeAdbDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        TcpStream::connect_timeout(&addr, Duration::from_millis(100)).ok();
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

/// Connect a device to the stand-in adb.
fn plug(dir: &Path, id: &str, hardware: &str, model: &str) -> Result<()> {
    device(&dir.join("devices"), id, hardware, model)
}

fn device(dir: &Path, id: &str, hardware: &str, model: &str) -> Result<()> {
    fs_err::write(
        dir.join(id.trim_start_matches("android:")),
        format!("{hardware}\n{model}\n"),
    )?;
    Ok(())
}

fn test(dir: &Path) -> Result<()> {
    let control = Control::connect()?;
    for phone in ids(&control, "addedPhones")? {
        show(&control, "add-device-drop", &phone)?;
    }
    refusing_adds_nothing(&control)?;
    let handle = add_and_allow(&control)?;
    removing_ends_the_session(&control, handle)?;
    adding_while_the_card_waits(&control, handle)?;
    answering_after_background_scans(&control)?;
    replacing_the_phone_voids_the_card(&control, dir)?;
    devices_sharing_a_serial_are_told_apart(&control, dir)?;
    switching_ends_the_session(&control)?;
    replacing_an_added_phone_voids_its_approval(&control, dir)?;
    an_unread_device_gets_no_session_without_a_card(&control, dir)?;
    a_device_swapped_during_a_scan_is_not_offered(&control, dir)
}

fn show(control: &Control, surface: &str, phone: &str) -> Result<Value> {
    control.call("debugShow", json!({ "surface": surface, "phoneId": phone }))
}

fn ids(control: &Control, key: &str) -> Result<Vec<String>> {
    let phones = control.call("debugPhones", json!({}))?;
    Ok(phones[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect())
}

/// Ask for `phone`, run `meanwhile` with the card up, then answer it.
fn ask(
    control: &Control,
    phone: &str,
    allow: bool,
    meanwhile: impl FnOnce() -> Result<()>,
) -> Result<Reply> {
    let asked = control.begin(
        "useDisplay",
        json!({ "sessionKey": "e2e-phoneadd", "client": "e2e", "phone": phone, "title": "phoneadd" }),
    )?;
    let card = || {
        control
            .call("debugCard", json!({}))
            .is_ok_and(|card| !card["buttons"]["phone-allow"].is_null())
    };
    check(
        "asking for the phone shows the card",
        within_every(100, 10, card),
        phone,
    );
    meanwhile()?;
    control.call("debugAnswerPhone", json!({ "allow": allow }))?;
    asked.reply()
}

fn refused_without_card(control: &Control, phone: &str, name: &str) -> Result<()> {
    let asked = control.begin(
        "useDisplay",
        json!({ "sessionKey": "e2e-phoneadd", "client": "e2e", "phone": phone, "title": "phoneadd" }),
    )?;
    let card = within_every(100, 3, || {
        control
            .call("debugCard", json!({}))
            .is_ok_and(|card| !card["buttons"]["phone-allow"].is_null())
    });
    if card {
        control.call("debugAnswerPhone", json!({ "allow": false }))?;
    }
    let refused = asked.reply()?.error.map(|e| e.message);
    check(
        name,
        !card && refused.is_some(),
        format!("card {card}, {refused:?}"),
    );
    Ok(())
}

fn refusing_adds_nothing(control: &Control) -> Result<()> {
    let start = ids(control, "shown")?;
    check(
        "connected phones stay hidden until added",
        start.is_empty(),
        format!("{start:?}"),
    );
    let refused = ask(control, "pixel", false, || Ok(()))?;
    let message = refused.error.map(|e| e.message).unwrap_or_default();
    check(
        "a refusal names no phone to the agent",
        message.contains("No phone was added") && !message.contains("Pixel"),
        &message,
    );
    let added = ids(control, "addedPhones")?;
    check(
        "a refusal adds nothing",
        added.is_empty(),
        format!("{added:?}"),
    );
    Ok(())
}

fn add_and_allow(control: &Control) -> Result<u64> {
    let reply = ask(control, "pixel", true, || Ok(()))?;
    let attached = reply
        .result
        .with_context(|| format!("Add & Allow failed: {:?}", reply.error))?;
    let handle = attached["displayId"].as_u64().unwrap_or_default();
    check(
        "Add & Allow attaches the phone",
        attached["displayKind"] == "phone" && handle != 0,
        attached["displayKind"].to_string(),
    );
    let listed = attached["phones"].to_string();
    check(
        "the agent hears only of the added phone",
        listed.contains(USB) && !listed.contains(OTHER) && !listed.contains("Galaxy"),
        &listed,
    );
    show(control, "add-device", USB)?;
    show(control, "add-device-network", USB)?;
    let grouped = within_every(200, 10, || {
        ids(control, "foundPhones").is_ok_and(|found| found.iter().any(|id| id == LAN))
    });
    let shown = ids(control, "shown")?;
    let added = ids(control, "addedPhones")?;
    check(
        "USB and LAN with one hardware serial are one device",
        grouped && shown == [USB] && added == [USB],
        format!("found LAN {grouped}, shown {shown:?}, added {added:?}"),
    );
    Ok(handle)
}

fn removing_ends_the_session(control: &Control, handle: u64) -> Result<()> {
    show(control, "add-device-drop", USB)?;
    let shown = ids(control, "shown")?;
    check(
        "removing hides the phone",
        shown.is_empty(),
        format!("{shown:?}"),
    );
    old_handle_is_dead(control, handle, "removing the phone ends its session")
}

fn old_handle_is_dead(control: &Control, handle: u64, name: &str) -> Result<()> {
    let asked = control.send(
        "requestHelp",
        json!({ "displayId": handle, "reason": "Is this handle alive?" }),
    )?;
    let message = asked.error.map(|e| e.message).unwrap_or_default();
    check(name, message.contains("was removed or switched"), &message);
    Ok(())
}

fn adding_while_the_card_waits(control: &Control, old: u64) -> Result<()> {
    let reply = ask(control, "galaxy", true, || {
        show(control, "add-device-add", OTHER).map(drop)
    })?;
    check(
        "Add & Allow works for a phone added while the card waited",
        reply.result.is_some(),
        format!("{:?}", reply.error),
    );
    show(control, "add-device-add", USB)?;
    old_handle_is_dead(control, old, "adding a phone again revives no old handle")
}

/// Added phones are scanned for in the background while the card waits.
fn answering_after_background_scans(control: &Control) -> Result<()> {
    show(control, "add-device-drop", OTHER)?;
    show(control, "add-device-close", OTHER)?;
    let added = ids(control, "addedPhones")?;
    check(
        "another phone is added and scanned for",
        added == [USB],
        format!("{added:?}"),
    );
    let reply = ask(control, "galaxy", true, || {
        let lost = within_every(100, 8, || {
            ids(control, "foundPhones").is_ok_and(|found| !found.iter().any(|id| id == OTHER))
        });
        check(
            "background scans keep the phone the card names",
            !lost,
            format!("lost {lost}"),
        );
        Ok(())
    })?;
    check(
        "Add & Allow works after background scans",
        reply.result.is_some(),
        format!("{:?}", reply.error),
    );
    Ok(())
}

fn replacing_the_phone_voids_the_card(control: &Control, dir: &Path) -> Result<()> {
    for phone in [OTHER, USB] {
        show(control, "add-device-drop", phone)?;
    }
    show(control, "add-device-close", OTHER)?;
    let reply = ask(control, "galaxy", true, || {
        plug(dir, OTHER, "ANOTHERHW", "Galaxy_S25")?;
        let voided = within_every(100, 10, || {
            control
                .call("debugCard", json!({}))
                .is_ok_and(|card| card["buttons"]["phone-allow"].is_null())
        });
        check(
            "another device at the address takes the card away",
            voided,
            OTHER,
        );
        Ok(())
    })?;
    let added = ids(control, "addedPhones")?;
    check(
        "the replacement is not added",
        reply.result.is_none() && added.is_empty(),
        format!("{:?}, added {added:?}", reply.error),
    );
    let reply = ask(control, "galaxy", true, || {
        plug(dir, OTHER, "THIRDHW", "Galaxy_S25")
    })?;
    let added = ids(control, "addedPhones")?;
    check(
        "a device swapped right before Add & Allow gets no session",
        reply.result.is_none() && added.is_empty(),
        format!("{:?}, added {added:?}", reply.error),
    );
    plug(dir, OTHER, "unread", "Galaxy_S25")?;
    refused_without_card(
        control,
        "galaxy",
        "a device that can't be read brings no card",
    )?;
    plug(dir, OTHER, "THIRDHW", "Galaxy_S25")
}

/// Some makers ship every device with one serial.
fn devices_sharing_a_serial_are_told_apart(control: &Control, dir: &Path) -> Result<()> {
    const SHARED: &str = "0123456789ABCDEF";
    plug(dir, OTHER, SHARED, "Galaxy_S25")?;
    let reply = ask(control, "galaxy", true, || {
        plug(dir, OTHER, SHARED, "Galaxy_S26")
    })?;
    let added = ids(control, "addedPhones")?;
    check(
        "another device with the same serial gets no session",
        reply.result.is_none() && added.is_empty(),
        format!("{:?}, added {added:?}", reply.error),
    );
    let reply = ask(control, "galaxy", true, || Ok(()))?;
    check(
        "a device with a shared serial still attaches",
        reply.result.is_some(),
        format!("{:?}", reply.error),
    );
    show(control, "add-device-drop", OTHER)?;
    show(control, "add-device-close", OTHER)?;
    plug(dir, OTHER, "THIRDHW", "Galaxy_S25")
}

fn switching_ends_the_session(control: &Control) -> Result<()> {
    show(control, "add-device-drop", USB)?;
    let reply = ask(control, "pixel", true, || Ok(()))?;
    let attached = reply
        .result
        .with_context(|| format!("Add & Allow failed: {:?}", reply.error))?;
    let handle = attached["displayId"].as_u64().unwrap_or_default();
    show(control, "add-device", USB)?;
    show(control, "add-device-network", USB)?;
    let found = within_every(200, 10, || {
        ids(control, "foundPhones").is_ok_and(|found| found.iter().any(|id| id == LAN))
    });
    show(control, "add-device-add", LAN)?;
    let added = ids(control, "addedPhones")?;
    check(
        "switching replaces the connection",
        found && added == [LAN],
        format!("{added:?}"),
    );
    old_handle_is_dead(control, handle, "switching ends the session on the old one")
}

fn a_device_swapped_during_a_scan_is_not_offered(control: &Control, dir: &Path) -> Result<()> {
    // No scan runs in between while nothing is added.
    for phone in [LAN, OTHER] {
        show(control, "add-device-drop", phone)?;
    }
    show(control, "add-device-close", OTHER)?;
    plug(dir, EMULATOR, "Old_AVD", "Old_Tablet")?;
    device(&dir.join("swap"), EMULATOR, "New_AVD", "New_Tablet")?;
    refused_without_card(
        control,
        "tablet",
        "a device swapped during the scan brings no card",
    )?;
    check(
        "the swap ran",
        !dir.join("swap/emulator-5554").exists(),
        EMULATOR,
    );
    let reply = ask(control, "tablet", true, || Ok(()))?;
    let name = reply.result.map(|r| r["name"].clone());
    check(
        "the next request offers the new device by its own name",
        name == Some("New Tablet".into()),
        format!("{name:?} {:?}", reply.error),
    );
    Ok(())
}

fn screencaps(dir: &Path) -> usize {
    fs_err::read_to_string(dir.join("screencap.log"))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

/// The user's own words skip the card, so the phone must be recognized.
fn an_unread_device_gets_no_session_without_a_card(control: &Control, dir: &Path) -> Result<()> {
    show(control, "add-device", OTHER)?;
    let found = within_every(200, 10, || {
        ids(control, "foundPhones").is_ok_and(|found| found.iter().any(|id| id == OTHER))
    });
    show(control, "add-device-add", OTHER)?;
    show(control, "add-device-close", OTHER)?;
    let added = ids(control, "addedPhones")?;
    check(
        "the phone is added from Add Device",
        found && added.iter().any(|id| id == OTHER),
        format!("{added:?}"),
    );
    let use_it = || {
        control
            .begin(
                "useDisplay",
                json!({ "sessionKey": "e2e-phoneadd", "client": "e2e", "phone": "galaxy",
                        "title": "phoneadd", "userInstruction": "use my Galaxy" }),
            )?
            .reply()
    };
    show(control, "phone-viewer", OTHER)?;
    let streaming = within_every(100, 30, || {
        control.call("debugPhones", json!({})).is_ok_and(|p| {
            p["phoneStreams"][OTHER]["tier"].as_str() == Some("poll")
                && p["phoneStreams"][OTHER]["frames"].as_u64().unwrap_or(0) > 0
        })
    });
    check("the Viewer streams the recognized phone", streaming, OTHER);
    plug(dir, OTHER, "unread", "Galaxy_S25")?;
    let refused = use_it()?.error.map(|e| e.message).unwrap_or_default();
    check(
        "an unread device at an added phone's address gets no session",
        refused.contains("Cannot confirm Android identity"),
        &refused,
    );
    let tier = control.call("debugPhones", json!({}))?["phoneStreams"][OTHER]["tier"].clone();
    sleep_ms(200);
    let before_caps = screencaps(dir);
    sleep_ms(400);
    let after_caps = screencaps(dir);
    check(
        "an agent scan stops Viewer capture when Android identity fails",
        tier.is_null() && after_caps == before_caps,
        format!("tier {tier}, screencaps {before_caps} -> {after_caps}"),
    );
    show(control, "collapse", OTHER)?;
    plug(dir, OTHER, "FOURTHHW", "Galaxy_S25")?;
    let reply = use_it()?;
    check(
        "the added phone attaches once it is recognized",
        reply.result.is_some(),
        format!("{:?}", reply.error),
    );
    let handle = reply.result.unwrap_or_default()["displayId"].clone();
    let shot = || {
        control
            .send(
                "screenshot",
                json!({ "displayId": handle, "sessionKey": "e2e-phoneadd" }),
            )
            .map(|reply| reply.error.map(|e| e.message))
    };
    check(
        "its session sees the screen",
        shot()?.is_none(),
        handle.to_string(),
    );
    plug(dir, OTHER, "unread", "Galaxy_S25")?;
    let blind = within_every(500, 20, || {
        shot().is_ok_and(|error| error.is_some_and(|e| e.contains("Cannot confirm")))
    });
    check(
        "the session stops seeing a device that can't be read",
        blind,
        format!("{:?}", shot()?),
    );
    plug(dir, OTHER, "FOURTHHW", "Galaxy_S25")
}

/// The card for a phone already added, answered before a background scan.
fn replacing_an_added_phone_voids_its_approval(control: &Control, dir: &Path) -> Result<()> {
    show(control, "add-device-add", OTHER)?;
    show(control, "add-device-close", OTHER)?;
    let reply = ask(control, "galaxy", true, || {
        plug(dir, OTHER, "FOURTHHW", "Galaxy_S25")
    })?;
    let added = ids(control, "addedPhones")?;
    check(
        "a device swapped right before Allow gets no session",
        reply.result.is_none() && !added.iter().any(|id| id == OTHER),
        format!("{:?}, added {added:?}", reply.error),
    );
    Ok(())
}
