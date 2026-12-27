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
//! - Switching the connection ends the session on the old one.
//! - USB and network routes with one hardware serial are one device.
//! - Removing the phone ends the session, and its old handle stays dead
//!   after the phone is added again.
//!
//! The cards show on your screen for a moment. No virtual display, nothing
//! moves your pointer.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e phoneadd

use std::path::Path;
use std::process::ExitCode;

use agent_screen_tests::control::Reply;
use agent_screen_tests::{
    Control, check, json, put_back_autonomy, root, run_e2e_only, set_autonomy_file, start_test_app,
    stop_test_app, within_every, write_picture,
};
use anyhow::{Context, Result};
use serde_json::Value;

const USB: &str = "android:E2EPIXEL9";
const LAN: &str = "android:192.168.254.42:5555";
const OTHER: &str = "android:E2EGALAXY";

fn main() -> ExitCode {
    run_e2e_only(|| {
        let dir = std::env::temp_dir().join(format!("agentscreen-phoneadd-{}", std::process::id()));
        fs_err::create_dir_all(dir.join("devices"))?;
        write_picture(&dir.join("screen.png"))?;
        plug(&dir, USB, "PIXEL9HW", "Pixel_9")?;
        plug(&dir, LAN, "PIXEL9HW", "Pixel_9")?;
        plug(&dir, OTHER, "GALAXYHW", "Galaxy_S25")?;

        stop_test_app();
        let before = set_autonomy_file(&json!({ "mode": "ask", "protected": [] }))?;
        let adb = root().join("tests/e2e/fixtures/adb/adb");
        let result = start_test_app(&[
            ("ADB", &adb.to_string_lossy()),
            ("FAKE_ADB_DIR", &dir.to_string_lossy()),
        ])
        .and_then(|()| test(&dir));
        if let Ok(control) = Control::connect() {
            for phone in [USB, LAN, OTHER] {
                show(&control, "add-device-drop", phone).ok();
            }
            control
                .call("debugShow", json!({ "surface": "add-device-close" }))
                .ok();
        }
        stop_test_app();
        put_back_autonomy(before);
        fs_err::remove_dir_all(&dir).ok();
        result
    })
}

/// Connect a device to the stand-in adb.
fn plug(dir: &Path, id: &str, hardware: &str, model: &str) -> Result<()> {
    let address = id.trim_start_matches("android:");
    fs_err::write(
        dir.join("devices").join(address),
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
    switching_ends_the_session(&control)?;
    replacing_an_added_phone_voids_its_approval(&control, dir)?;
    an_unread_device_gets_no_session_without_a_card(&control, dir)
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
    plug(dir, OTHER, "", "Galaxy_S25")?;
    let reply = ask(control, "galaxy", true, || {
        plug(dir, OTHER, "THIRDHW", "Galaxy_S25")
    })?;
    let added = ids(control, "addedPhones")?;
    check(
        "a device that differs from an unread one is not added",
        reply.result.is_none() && added.is_empty(),
        format!("{:?}, added {added:?}", reply.error),
    );
    show(control, "add-device-drop", OTHER)?;
    show(control, "add-device-close", OTHER)?;
    Ok(())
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
    plug(dir, OTHER, "", "Galaxy_S25")?;
    let refused = use_it()?.error.map(|e| e.message).unwrap_or_default();
    check(
        "an unread device at an added phone's address gets no session",
        refused.contains("is not answering"),
        &refused,
    );
    plug(dir, OTHER, "FOURTHHW", "Galaxy_S25")?;
    let reply = use_it()?;
    check(
        "the added phone attaches once it is recognized",
        reply.result.is_some(),
        format!("{:?}", reply.error),
    );
    Ok(())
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
