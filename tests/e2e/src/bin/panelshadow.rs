//! Every floating card draws one outline and one shadow: on macOS 26
//! WindowServer draws a panel's shadow and a light outline around its
//! whole window, so a card that draws its own border showed two outlines.
//! Each card here, shown with `debugShow`, has no WindowServer shadow
//! (`native::own_shadow`) and sits in its window with the margin its own
//! shadow takes. Captures each window alone, shadow included, under
//! target/e2e. No display; each card shows on your screen for a moment.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e panelshadow

use std::process::ExitCode;

use agent_screen_tests::{
    CARD_MARGIN, Control, Value, check, debug_pid, instance, json, out, run, sh, sleep_ms,
    start_test_app, stop_test_app, windows_of,
};
use anyhow::{Context, Result};

/// The surface `debugShow` opens, the panel `debugPanels` names, and the
/// surface that puts it away.
const CARDS: &[(&str, &str, &str)] = &[
    ("crash-card", "crash", "crash-card-dismiss"),
    ("update-card", "update", "update-card-later"),
    ("spaces-card", "spaces", "spaces-card-later"),
    ("report-card", "report", "report-card-later"),
    ("input-bar-keyboard", "bar", "input-bar-stop"),
    ("peek", "peek", "hide"),
];

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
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
        &["-x", "-o", "-l", &id.to_string(), file.to_str().unwrap()],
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
            let [top, left, bottom, right] = CARD_MARGIN;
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
        // The Input Bar draws nothing without a display to name; `glow`
        // captures it on one.
        let shown = shown.filter(|_| name != "bar");
        match shown {
            Some(w) => println!(
                "     {}",
                capture_window(&format!("panelshadow-{name}"), w.id)?.display()
            ),
            None => println!("     {name}: no window to capture"),
        }
        control.call("debugShow", json!({ "surface": away }))?;
        sleep_ms(500);
    }
    Ok(())
}
