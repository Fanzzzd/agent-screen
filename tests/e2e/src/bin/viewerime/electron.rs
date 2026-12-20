//! The Electron page's field and the Viewer's routing counters, for `viewerime`.

use agent_screen_tests::{
    Control, allow_on_your_screen, check, e2e_println, fixture, json, out, sleep_ms,
};
use anyhow::{Context, Result};
use serde_json::Value;

/// Each key press's final route so far, by key code, as the app reports
/// them.
pub(super) fn routes(control: &Control) -> Vec<(u64, String)> {
    control.call("debugViewer", json!({})).unwrap_or_default()["routes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| Some((r[0].as_u64()?, r[1].as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// How many compositions the app dropped as a lookup found a password
/// field: one the lookup came too late for.
pub(super) fn secure_found(control: &Control) -> u64 {
    control.call("debugViewer", json!({})).unwrap_or_default()["secureFound"]
        .as_u64()
        .unwrap_or(u64::MAX)
}

/// The final routes of the key presses after the first `from`, waiting up
/// to 2 s until there are `count`.
pub(super) fn routes_after(control: &Control, from: usize, count: usize) -> Vec<(u64, String)> {
    for _ in 0..40 {
        if routes(control).len() >= from + count {
            break;
        }
        sleep_ms(50);
    }
    routes(control).into_iter().skip(from).collect()
}

/// A field on the Electron harness page composes as Field's does, from
/// the first word typed at once after the click: the keys wait for the
/// lookup, which only has to answer, not find the field, which Electron
/// may not report yet.
pub(super) fn electron_field(
    control: &Control,
    key: &str,
    id: u64,
    (width, height): (f64, f64),
) -> Result<()> {
    let electron = out().join("Electron.app");
    if !electron.exists() {
        e2e_println!("     no target/e2e/Electron.app: the Electron field isn't checked");
        return Ok(());
    }
    // The agent starts it: the user hands the display back first.
    control.call(
        "debugShow",
        json!({ "surface": "primary", "displayId": id }),
    )?;
    sleep_ms(600);
    allow_on_your_screen(
        "Electron",
        800,
        "Electron may show its window on the main screen for a moment as it starts",
    );
    control.call(
        "launchApp",
        json!({ "sessionKey": key, "displayId": id, "app": electron.to_str(),
                "arguments": [fixture("electron").to_str()],
                "environment": { "HARNESS_BACKGROUND": "1", "HARNESS_PASSWORD_FOCUS": "1", "HARNESS_DISPLAY": id.to_string() } }),
    )?;
    let harness = || -> Option<Value> {
        let list = control
            .call("listWindows", json!({ "displayId": id }))
            .ok()?;
        list["windows"]
            .as_array()?
            .iter()
            .find(|w| w["app"] == "Electron" && w["kind"] == "window")
            .cloned()
    };
    let mut window = None;
    for _ in 0..50 {
        window = harness();
        if window.is_some() {
            break;
        }
        sleep_ms(200);
    }
    let window = window.context("no Electron window")?;
    let number = |name: &str| window[name].as_f64().unwrap_or(0.0);
    // The page's fields, 30 pt high, 8 pt above the bottom: a text field
    // from the left edge, a password field 320 pt in.
    let click = |x: f64| {
        control.call(
            "debugViewerInput",
            json!({ "kind": "stageFocus", "source": "inputMethod",
                    "x": (number("x") + x) / width,
                    "y": (number("y") + number("height") - 8.0 - 15.0) / height }),
        )
    };
    let key = |code: u16, characters: &str, ime: &str| -> String {
        control
            .call(
                "debugViewerInput",
                json!({ "kind": "key", "code": code, "characters": characters,
                        "source": "inputMethod", "ime": ime }),
            )
            .map_or_else(
                |e| e.to_string(),
                |r| format!("{} by {}", r["route"], r["secrecy"]),
            )
    };
    // The password field first, before anything asked Electron for its
    // page: until the page is up, the lookup can't see the field, and a
    // letter typed at once must not compose.
    control.call(
        "debugViewerInput",
        json!({"kind":"stageFocus","source":"inputMethod"}),
    )?;
    let (from, found) = (routes(control).len(), secure_found(control));
    let typed = key(0, "a", "mark:a");
    // The letter waits for the lookup up to `HOLD_MS` (400 ms), and the
    // page, busy answering its first accessibility calls, shows it in its
    // title up to a second after that.
    let typed_at = std::time::Instant::now();
    let has_letter = |title: &str| title.trim_matches('"').split(' ').any(|p| p == "secret=a");
    let mut title = String::new();
    while typed_at.elapsed().as_millis() < 2000 {
        sleep_ms(200);
        title = harness()
            .map(|w| w["title"].to_string())
            .unwrap_or_default();
        if has_letter(&title) {
            break;
        }
    }
    let went = routes_after(control, from, 1);
    check(
        "a letter typed at once into an Electron page's password field goes as a key, never composed",
        went == [(0, "raw".to_string())] && secure_found(control) == found && has_letter(&title),
        format!(
            "{typed} then {went:?}, compositions dropped {found} then {}: {title}",
            secure_found(control)
        ),
    );
    // The page is up within 3 s of being asked for.
    sleep_ms(3000);
    click(60.0)?;
    // Typed at once: the keys wait for the click's lookup.
    let first = key(45, "n", "mark:n");
    key(34, "i", "mark:ni");
    let committed = key(49, " ", "insert:你好");
    check(
        "the first word in an Electron page's field composes",
        (first.starts_with("\"inputMethod\"") || first.starts_with("\"held\""))
            && (committed.starts_with("\"text\"") || committed.starts_with("\"held\"")),
        format!("{first} {committed}"),
    );
    sleep_ms(800);
    let title = harness()
        .map(|w| w["title"].to_string())
        .unwrap_or_default();
    check(
        "the Electron page's field gets exactly 你好",
        title.ends_with("typed=你好\""),
        &title,
    );
    Ok(())
}
