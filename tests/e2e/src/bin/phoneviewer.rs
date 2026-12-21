//! The phone Viewer's frame and controls, on synthetic test phones, so no
//! real device is touched:
//!
//! - The Viewer's window has no WindowServer shadow or outline: the card
//!   draws one outline, its border, and one shadow, in a clear margin of
//!   the window (`native::own_shadow`). An iPhone in iPhone Mirroring can
//!   press no side key, so it shows none and its card has no gutter; a
//!   phone with side keys (Android) shows the keys it can press.
//! - Each control the user clicks reaches the phone: Home, Switcher and
//!   Spotlight, Back and Recents, the side keys, a click on the screen,
//!   then Collapse, through AppKit's event loop and GPUI's hit testing.
//! - A window-backed phone whose app is in front on the user's screen
//!   takes the user's Viewer input, and still refuses an agent's (ADR
//!   0001). Input the phone refuses shows its reason in the Viewer.
//!
//! Captures the Viewer window alone, its shadow included, under target/e2e.
//! The Viewer shows on your screen for a few seconds. No virtual display,
//! nothing moves your pointer.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e phoneviewer

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, card_margin, check, debug_pid, e2e_println, json, out, probe, run_e2e_only, sh,
    sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};

const MIRRORING: &str = "ios-mirror:e2e-phoneviewer";
const ANDROID: &str = "android:e2e-phoneviewer";
const SESSION: &str = "e2e-phoneviewer";

fn main() -> ExitCode {
    run_e2e_only(|| {
        stop_test_app();
        let result = start_test_app(&[]).and_then(|()| test());
        if let Ok(control) = Control::connect() {
            control
                .call("debugShow", json!({ "surface": "collapse" }))
                .ok();
            for id in [MIRRORING, ANDROID] {
                control
                    .call("debugRemovePhone", json!({ "phoneId": id }))
                    .ok();
            }
        }
        stop_test_app();
        result
    })
}

fn register(control: &Control, id: &str, extra: &Value) -> Result<()> {
    let mut params = if id == MIRRORING {
        json!({
            "phoneId": id, "name": "iPhone Mirroring (E2E iPhone)",
            "platform": "iphone_mirroring", "width": 428, "height": 930,
            "available": true, "osVersion": null,
        })
    } else {
        json!({
            "phoneId": id, "name": "E2E Pixel", "platform": "android",
            "width": 1080, "height": 2400, "available": true,
        })
    };
    if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
        params.extend(extra.clone());
    }
    control.call("debugRegisterPhone", params)?;
    Ok(())
}

fn rect(value: &Value) -> Option<[f64; 4]> {
    let list = value.as_array()?;
    let mut out = [0.0; 4];
    for (i, v) in list.iter().take(4).enumerate() {
        out[i] = v.as_f64()?;
    }
    (list.len() == 4).then_some(out)
}

/// Open `id` in the Viewer and wait for it to settle.
fn open(control: &Control, id: &str) -> Result<Value> {
    control.call(
        "debugShow",
        json!({ "surface": "phone-viewer", "phoneId": id }),
    )?;
    // The Viewer springs open from the menu bar.
    sleep_ms(1500);
    control.call("debugPhones", json!({}))
}

/// Capture the Viewer window alone, its shadow included.
fn capture_viewer(name: &str, frame: [f64; 4]) -> Result<std::path::PathBuf> {
    let pid = debug_pid().context("no test app")?.to_string();
    let windows = probe(&["windows", &pid])?;
    let id = windows
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|w| {
            let near =
                |key: &str, want: f64| w[key].as_f64().is_some_and(|v| (v - want).abs() < 2.0);
            near("width", frame[2]) && near("height", frame[3])
        })
        .and_then(|w| w["id"].as_u64())
        .context("no Viewer window on screen")?;
    let file = out().join(format!("{name}.png"));
    sh(
        "/usr/sbin/screencapture",
        &["-x", "-l", &id.to_string(), &file.to_string_lossy()],
    )?;
    Ok(file)
}

fn record(control: &Control, id: &str) -> Result<Value> {
    control.call("debugPhoneActions", json!({ "phoneId": id }))
}

fn tail(list: &Value, n: usize) -> Vec<String> {
    let all: Vec<String> = list
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    all[all.len().saturating_sub(n)..].to_vec()
}

/// Click the Viewer's control `control` as the user's click arrives and
/// return what the phone took since.
fn click(control: &Control, phone: &str, target: &str) -> Result<(Value, Value)> {
    let before = record(control, phone)?;
    let clicked = control.send("debugPhoneViewerClick", json!({ "control": target }))?;
    if let Some(error) = clicked.error {
        anyhow::bail!("{target}: {}", error.message);
    }
    sleep_ms(400);
    Ok((before, record(control, phone)?))
}

fn grew(before: &Value, after: &Value, key: &str) -> Vec<String> {
    let n = before[key].as_array().map_or(0, Vec::len);
    after[key]
        .as_array()
        .map(|l| {
            l.iter()
                .skip(n)
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// The Viewer's window draws no WindowServer shadow or outline, and its
/// card sits in it with `card_margin()` around, where the card's own shadow
/// goes, plus the side keys' gutter when `gutter`.
fn layout_checks(name: &str, layout: &Value, gutter: f64) -> Result<[f64; 4]> {
    let frame = rect(&layout["viewerFrame"]).context("no Viewer frame")?;
    let card = rect(&layout["viewerControls"]["viewer-phone"]).context("no card")?;
    // Measured inside the card's 1-pt border.
    let [top, left, bottom, right] = card_margin().map(|m| m + 1.0);
    check(
        &format!("{name}: the card sits in the Viewer window with room for its shadow"),
        (card[0] - left - gutter).abs() < 0.5
            && (card[1] - top).abs() < 0.5
            && (card[2] - (frame[2] - left - right - 2.0 * gutter)).abs() < 0.5
            && (card[3] - (frame[3] - top - bottom)).abs() < 0.5,
        format!("card {card:?} window {frame:?}"),
    );
    check(
        &format!("{name}: WindowServer draws no shadow or outline for the Viewer"),
        layout["viewerShadow"] == false,
        layout["viewerShadow"].to_string(),
    );
    Ok(frame)
}

fn side_keys(layout: &Value) -> Vec<String> {
    let mut keys: Vec<String> = layout["viewerControls"]
        .as_object()
        .map(|m| {
            m.keys()
                .filter(|k| k.starts_with("phone-key-"))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    keys.sort();
    keys
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    mirroring_viewer_and_dock(&control)?;
    app_in_front(&control)?;
    refused_input_says_why(&control)?;
    android_side_keys(&control)?;
    collapse_puts_viewer_away(&control)
}

fn mirroring_viewer_and_dock(control: &Control) -> Result<()> {
    register(control, MIRRORING, &json!({}))?;
    let layout = open(control, MIRRORING)?;
    check(
        "the Viewer shows the iPhone Mirroring phone",
        layout["viewerPhone"] == MIRRORING,
        layout["viewerPhone"].to_string(),
    );
    let frame = layout_checks("iPhone Mirroring", &layout, 0.0)?;
    check(
        "iPhone Mirroring shows no side keys, as it can press none",
        side_keys(&layout).is_empty(),
        format!("{:?}", side_keys(&layout)),
    );
    let file = capture_viewer("phoneviewer-mirroring", frame)?;
    e2e_println!("     {}", file.display());

    let before = record(control, MIRRORING)?;
    control.call("debugViewerResize", json!({"dx": 0, "dy": 50}))?;
    sleep_ms(350);
    let resized = control.call("debugPhones", json!({}))?;
    let after = layout_checks("resized iPhone Mirroring", &resized, 0.)?;
    check(
        "dragging the Viewer corner scales both axes without pressing the phone",
        after[3] > frame[3]
            && ((after[2] - frame[2]) - (after[3] - frame[3]) * 428. / 930.).abs() < 1.
            && grew(&before, &record(control, MIRRORING)?, "direct").is_empty(),
        format!("before {frame:?}, after {after:?}"),
    );

    // Each dock key reaches the phone.
    for (target, key) in [
        ("phone-home", "home"),
        ("phone-recents", "recents"),
        ("phone-menu", "menu"),
    ] {
        let (before, after) = click(control, MIRRORING, target)?;
        let pressed = grew(&before, &after, "keys");
        check(
            &format!("iPhone Mirroring: {target} presses {key}"),
            pressed == [key],
            format!("{pressed:?}"),
        );
    }
    // A click on the screen reaches it as a press and a release.
    let (before, after) = click(control, MIRRORING, "phone-screen")?;
    let direct = grew(&before, &after, "direct");
    check(
        "iPhone Mirroring: a click on the screen reaches the phone",
        direct == ["PointerDown", "PointerUp"],
        format!("{direct:?}"),
    );
    Ok(())
}

fn app_in_front(control: &Control) -> Result<()> {
    let front = probe(&["frontpid"])?.trim().to_string();
    let focused = probe(&["focused", &front])?.trim().to_string();
    register(
        control,
        MIRRORING,
        &json!({
            "windowPid": front.parse::<i64>().unwrap_or(0),
            "windowId": focused.parse::<i64>().unwrap_or(0),
        }),
    )?;
    // An agent's key would reach the user's front app: refused (ADR 0001).
    let attached = control.send(
        "useDisplay",
        json!({
            "sessionKey": SESSION, "client": "e2e", "phone": MIRRORING,
            "userInstruction": "test the phone Viewer",
        }),
    )?;
    let handle = attached
        .result
        .as_ref()
        .and_then(|r| r["displayId"].as_u64())
        .context(format!("useDisplay: {:?}", attached.error))?;
    let note = attached
        .result
        .as_ref()
        .and_then(|r| r["note"].as_str())
        .unwrap_or_default();
    check(
        "a mirror attachment directs the agent to screenshots without advertising a native tree",
        note.contains("screenshot")
            && !note.contains("get_window_state")
            && !note.contains("act_on_element"),
        note,
    );
    let refused = control.send("key", json!({ "displayId": handle, "keys": "home" }))?;
    check(
        "an agent's key to a phone whose app is in front is refused",
        refused
            .error
            .as_ref()
            .is_some_and(|e| e.message.contains("in front")),
        format!("{:?}", refused.error),
    );
    control
        .call("endDisplay", json!({ "displayId": handle }))
        .ok();
    // The user's own click in the Viewer is theirs to send.
    let (before, after) = click(control, MIRRORING, "phone-home")?;
    check(
        "the user's Home reaches a phone whose app is in front",
        grew(&before, &after, "keys") == ["home"],
        format!("{:?}", grew(&before, &after, "keys")),
    );
    let (before, after) = click(control, MIRRORING, "phone-screen")?;
    check(
        "the user's click reaches the screen of a phone whose app is in front",
        grew(&before, &after, "direct") == ["PointerDown", "PointerUp"],
        format!("{:?}", grew(&before, &after, "direct")),
    );
    Ok(())
}

fn refused_input_says_why(control: &Control) -> Result<()> {
    register(
        control,
        MIRRORING,
        &json!({ "failWith": "iPhone Mirroring window is not open. Open iPhone Mirroring and unlock once on your Mac." }),
    )?;
    click(control, MIRRORING, "phone-home")?;
    let layout = control.call("debugPhones", json!({}))?;
    let notice = layout["viewerNotice"].as_str().unwrap_or_default();
    check(
        "a closed mirroring window shows a localized recovery instruction",
        notice
            == agent_screen_tests::t(
                "Open iPhone Mirroring on this Mac to reconnect.",
                "请在这台 Mac 上打开“iPhone 镜像”以重新连接。",
            ),
        layout["viewerNotice"].to_string(),
    );
    register(control, MIRRORING, &json!({}))?;
    Ok(())
}

fn android_side_keys(control: &Control) -> Result<()> {
    register(control, ANDROID, &json!({}))?;
    let layout = open(control, ANDROID)?;
    let frame = layout_checks("Android", &layout, 6.0)?;
    let keys = side_keys(&layout);
    check(
        "Android shows its four side keys",
        keys == [
            "phone-key-mute",
            "phone-key-power",
            "phone-key-volume-down",
            "phone-key-volume-up",
        ],
        format!("{keys:?}"),
    );
    // Outside the margin, where the window takes the pointer: a key in the
    // margin would let clicks through to the window below.
    let [_, left, _, right] = card_margin();
    let inside = keys.iter().all(|k| {
        rect(&layout["viewerControls"][k])
            .is_some_and(|r| r[0] >= left - 0.5 && r[0] + r[2] <= frame[2] - right + 0.5)
    });
    check(
        "Android's side keys sit inside the window's clickable area",
        inside,
        String::new(),
    );
    let file = capture_viewer("phoneviewer-android", frame)?;
    e2e_println!("     {}", file.display());
    for (target, key) in [
        ("phone-key-mute", "mute"),
        ("phone-key-volume-up", "volume_up"),
        ("phone-key-volume-down", "volume_down"),
        ("phone-key-power", "power"),
        ("phone-back", "back"),
        ("phone-home", "home"),
        ("phone-recents", "recents"),
    ] {
        let (before, after) = click(control, ANDROID, target)?;
        let pressed = grew(&before, &after, "keys");
        check(
            &format!("Android: {target} presses {key}"),
            pressed == [key],
            format!("{pressed:?}"),
        );
    }
    let (before, after) = click(control, ANDROID, "phone-screen")?;
    check(
        "Android: a click on the screen taps the phone",
        tail(&after["actions"], 1) == ["Tap"]
            && after["actions"].as_array().map_or(0, Vec::len)
                > before["actions"].as_array().map_or(0, Vec::len),
        after["actions"].to_string(),
    );
    Ok(())
}

fn collapse_puts_viewer_away(control: &Control) -> Result<()> {
    // `click` waits 400 ms, longer than the 320 ms collapse.
    let clicked = control.send(
        "debugPhoneViewerClick",
        json!({ "control": "phone-collapse" }),
    )?;
    if let Some(error) = clicked.error {
        anyhow::bail!("phone-collapse: {}", error.message);
    }
    sleep_ms(120);
    let mid = control.call("debugPhones", json!({}))?;
    let state = |l: &Value| {
        format!(
            "phone {} drawn {} collapsing {}",
            l["viewerPhone"], l["viewerDrawnPhone"], l["viewerCollapsing"]
        )
    };
    check(
        "The phone card keeps drawing the phone while it collapses",
        mid["viewerPhone"].is_null()
            && mid["viewerDrawnPhone"] == ANDROID
            && mid["viewerCollapsing"] == true,
        state(&mid),
    );
    sleep_ms(500);
    let layout = control.call("debugPhones", json!({}))?;
    check(
        "Collapse puts the phone Viewer away",
        layout["viewerPhone"].is_null()
            && layout["viewerDrawnPhone"].is_null()
            && layout["viewerCollapsing"] == false,
        state(&layout),
    );
    Ok(())
}
