//! Three "+" in quick succession: each tile grows in while the last is
//! still growing and displays arrive meanwhile. Once all have come, Peek is
//! one card the size of its window, showing every display once.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e peekrapid
//!
//! Makes 4 displays: the stage and three new ones.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, capture, card_margin, check, debug_pid, json, open_stage, pixel, run_e2e, sleep_ms,
    windows_of, with_test_app,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    run_e2e(|| {
        // No spares made meanwhile: every "+" makes a display.
        with_test_app(
            &[
                ("AGENTSCREEN_LANG", "en"),
                ("AGENTSCREEN_IDLE_SECS", "1000000"),
            ],
            test,
        )
    })
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let pid = debug_pid().context("no test app")?;
    open_stage(&control)?;
    let before: Vec<u64> = windows_of(pid).iter().map(|w| w.id).collect();
    // Opened by a click, as the user does: Peek takes the keyboard.
    control.call("debugShow", json!({ "surface": "click" }))?;
    sleep_ms(600);
    let peek = windows_of(pid)
        .into_iter()
        .find(|w| !before.contains(&w.id))
        .context("Peek didn't open")?;
    for _ in 0..3 {
        control.call("debugShow", json!({ "surface": "create" }))?;
        sleep_ms(
            std::env::var("GAP_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1500),
        );
    }
    sleep_ms(5000);
    let after = windows_of(pid)
        .into_iter()
        .find(|w| w.id == peek.id)
        .context("Peek closed")?;
    let shot = capture("peekrapid", [after.x, after.y, after.width, after.height])?;
    // Four display tiles and the "+": the card fills the window less the
    // margin for its shadow (`card_margin`), so look 3 pt inside it.
    let wide = after.width;
    let [_, margin_left, _, margin_right] = card_margin();
    let left = pixel(&shot, margin_left + 3.0, after.height / 2.0);
    let right = pixel(&shot, after.width - margin_right - 3.0, after.height / 2.0);
    let gray = |p: &[f64]| p.len() >= 3 && p[0] > 25.0 && (p[2] - p[0]).abs() < 12.0;
    check(
        "Peek is one card filling its window after three quick +",
        gray(&left) && gray(&right),
        format!(
            "window {wide} wide; left {left:?}, right {right:?} in {}",
            shot.display()
        ),
    );
    control.call("debugShow", json!({ "surface": "hide" }))?;
    Ok(())
}
