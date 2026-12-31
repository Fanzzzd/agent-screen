//! A display keeps the size it was made with (issue #33). Under load,
//! WindowServer switched a 1600×1000 display to 800×600 by itself; `tools/
//! mode.swift` makes the same switch, and the display is back at 1600×1000
//! at 2x within 3 s, with a line in the display log that says so.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e holdmode
//!
//! Makes 1 display.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, check, e2e_log_text, e2e_println, json, run_e2e_en, sh, sh_lenient, sleep_ms, tool,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    run_e2e_en(test)
}

fn mode(id: u64) -> Result<String> {
    Ok(sh(tool("mode")?, &[&id.to_string()])?.trim().to_string())
}

/// Wait up to 3 s for display `id`, now in mode `now`, to be back in mode
/// `wanted`, with a line past byte `from` of the display log that says so:
/// the last mode seen and that line. Agent Screen may switch it back before
/// the first look, and notes it in the log once done.
fn wait_restored(
    id: u64,
    wanted: &str,
    from: usize,
    mut now: String,
) -> Result<(String, Option<String>)> {
    let mut note = None;
    for _ in 0..30 {
        sleep_ms(100);
        now = mode(id)?;
        note = e2e_log_text()
            .get(from..)
            .unwrap_or_default()
            .lines()
            .find(|l| l.contains(&format!("mode display={id} ")) && l.contains("ran at 800x600"))
            .map(str::to_string);
        if now == wanted && note.is_some() {
            break;
        }
    }
    Ok((now, note))
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let made = control.call(
        "createDisplay",
        json!({ "sessionKey": "holdmode", "title": "Hold mode", "width": 1600, "height": 1000 }),
    )?;
    let id = made["displayId"].as_u64().context("display id")?;
    sleep_ms(1000);
    let wanted = "1600 1000 3200";
    let before = mode(id)?;
    check(
        "the display runs at 1600×1000 at 2x",
        before == wanted,
        &before,
    );
    let before_log = e2e_log_text().len();
    let switched = sh_lenient(tool("mode")?, &[&id.to_string(), "800", "600"]);
    let dropped = mode(id)?;
    e2e_println!("  switched to 800×600: {} (now {dropped})", switched.trim());
    let (now, note) = wait_restored(id, wanted, before_log, dropped.clone())?;
    check(
        "after WindowServer drops its mode, the display is back at 1600×1000 at 2x",
        switched.trim() == "0" && now == wanted && note.is_some(),
        format!("right after the switch {dropped}, then {now}; display log: {note:?}"),
    );
    control.call(
        "endDisplay",
        json!({ "sessionKey": "holdmode", "displayId": id }),
    )?;
    sleep_ms(300);
    let before_spare_log = e2e_log_text().len();
    let switched_spare = sh_lenient(tool("mode")?, &[&id.to_string(), "800", "600"]);
    let (spare_now, spare_note) = wait_restored(id, wanted, before_spare_log, mode(id)?)?;
    check(
        "an idle spare display dropped to 800×600 also restores 1600×1000 at 2x",
        switched_spare.trim() == "0" && spare_now == wanted && spare_note.is_some(),
        format!("spare mode {spare_now}; display log: {spare_note:?}"),
    );
    Ok(())
}
