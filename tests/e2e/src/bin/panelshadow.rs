//! Every floating card draws one outline and one shadow: on macOS 26
//! WindowServer draws a panel's shadow and a light outline around its
//! whole window, so a card that draws its own border showed two outlines.
//! Each card here, shown with `debugShow`, has no WindowServer shadow
//! (`native::own_shadow`), sits in its window with the margin its own
//! shadow takes, and draws: a capture of its window alone is opaque over
//! the card, which lies whole on a screen below the menu bar (0.1.55's
//! cards showed clear windows). Captures each window alone, shadow included, under
//! target/e2e. No display; each card shows on your screen for a moment.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e panelshadow

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, card_margin, check, check_card_drawn, debug_pid, e2e_println, json, out,
    run_e2e_only, sh, sleep_ms, start_test_app, stop_test_app, windows_of,
};
use anyhow::{Context, Result};

/// The surface `debugShow` opens, the panel `debugPanels` names, and the
/// surface that puts it away.
const CARDS: &[(&str, &str, &str)] = &[
    ("crash-card", "crash", "crash-card-dismiss"),
    ("update-card", "update", "update-card-later"),
    ("report-card", "report", "report-card-later"),
    ("input-bar-keyboard", "bar", "input-bar-stop"),
    ("add-device", "device", "add-device-close"),
    ("peek", "peek", "hide"),
];

fn main() -> ExitCode {
    run_e2e_only(|| {
        stop_test_app();
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test());
        stop_test_app();
        result
    })
}

/// Capture the app's window `id` alone, its shadow included.
fn capture_window(name: &str, id: u64) -> Result<std::path::PathBuf> {
    let file = out().join(format!("{name}.png"));
    sh(
        "/usr/sbin/screencapture",
        &["-x", "-o", "-l", &id.to_string(), &file.to_string_lossy()],
    )?;
    Ok(file)
}

fn rect(value: &Value) -> Option<[f64; 4]> {
    let list = value.as_array()?;
    let v: Vec<f64> = list.iter().filter_map(Value::as_f64).collect();
    (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let pid = debug_pid().context("no test app")?;
    for &(surface, name, away) in CARDS {
        let before: Vec<u64> = windows_of(pid).iter().map(|w| w.id).collect();
        control.call("debugShow", json!({ "surface": surface }))?;
        sleep_ms(900);
        // A build from before `debugPanels` still captures its windows.
        let panels = control
            .call("debugPanels", json!({}))
            .unwrap_or(Value::Null);
        let panel = &panels[name];
        check(
            &format!("{name}: the card shows"),
            panel["visible"] == true,
            panel.to_string(),
        );
        check(
            &format!("{name}: WindowServer draws no shadow or outline for it"),
            panel["shadow"] == false,
            panel["shadow"].to_string(),
        );
        let (window, card) = (rect(&panel["window"]), rect(&panel["card"]));
        let inset = window.zip(card).is_some_and(|(w, c)| {
            let [top, left, bottom, right] = card_margin();
            (c[0] - w[0] - left).abs() < 0.5
                && (c[1] - w[1] - top).abs() < 0.5
                && (w[2] - c[2] - left - right).abs() < 0.5
                && (w[3] - c[3] - top - bottom).abs() < 0.5
        });
        check(
            &format!("{name}: the card sits in its window with room for its shadow"),
            inset,
            format!("window {window:?} card {card:?}"),
        );
        // The window that came with the card, or the one at its frame.
        let shown = windows_of(pid).into_iter().find(|w| {
            window.is_some_and(|f| {
                (w.x - f[0]).abs() < 1.0
                    && (w.y - f[1]).abs() < 1.0
                    && (w.width - f[2]).abs() < 1.0
                    && (w.height - f[3]).abs() < 1.0
            }) || (window.is_none() && !before.contains(&w.id) && w.layer > 0)
        });
        // The Input Bar draws nothing without a display to name, so it is
        // neither captured nor checked for drawing here; `glow` captures
        // it on one.
        let shown = shown.filter(|_| name != "bar");
        if name != "bar" {
            check_card_drawn(name, &format!("panelshadow-{name}-drawn"), shown.as_ref());
        }
        match shown {
            Some(w) => e2e_println!(
                "     {}",
                capture_window(&format!("panelshadow-{name}"), w.id)?.display()
            ),
            None => e2e_println!("     {name}: no window to capture"),
        }
        control.call("debugShow", json!({ "surface": away }))?;
        sleep_ms(500);
    }
    Ok(())
}
