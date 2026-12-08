//! The Spaces card, which tells the user once that every display shares
//! one macOS Space ("Displays have separate Spaces" off), shown with
//! `debugShow` in English and Chinese: it drops from the menu bar icon at
//! the Help Card's width, its two buttons fit it, Not Now hides it, and a
//! preview marks nothing as seen. It never opens System Settings. The
//! card drops on a stage display, out of your sight; `debugLocale` switches
//! the language in place. Captures it under target/e2e with
//! `debugSnapshot`. Makes 1 display.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e spacescard

use std::process::ExitCode;

use agent_screen_store::records::SpacesNoticed;
use agent_screen_tests::{
    Control, Frame, Value, card_of, check, debug_pid, e2e_record, instance, json, open_stage, out,
    run, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use base64::Engine;

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = (|| {
            let pid = debug_pid().context("no test app")?;
            let control = Control::connect()?;
            let stage = open_stage(&control)?;
            let mut result = Ok(());
            for lang in ["en", "zh"] {
                control.call("debugLocale", json!({ "lang": lang }))?;
                result = result.and(test(&control, pid, stage, lang));
            }
            let _ = control.call("debugLocale", json!({ "lang": "en" }));
            result
        })();
        stop_test_app();
        result
    })
}

fn test(control: &Control, pid: u32, stage: u64, lang: &str) -> Result<()> {
    let card = || -> Option<Frame> { card_of(pid, 320.0) };
    let state = || -> Result<Value> { control.call("debugCard", json!({})) };
    // Seen is the e2e instance's `spaces-noticed` record (ADR 0035).
    let noticed = || e2e_record::<SpacesNoticed>().is_some();
    let seen_before = noticed();

    check(
        &format!("{lang}: no Spaces card before"),
        card().is_none(),
        "",
    );
    control.call("debugShow", json!({ "surface": "spaces-card" }))?;
    sleep_ms(600);
    let shown = card();
    let debug = state()?;
    check(
        &format!("{lang}: the card drops at the Help Card's width"),
        shown.is_some() && debug["spaces"]["shown"] == true,
        format!("{shown:?} {}", debug["spaces"]),
    );
    let width = debug["width"].as_f64().unwrap_or(0.0);
    let height = shown.as_ref().map_or(0.0, |c| c.height);
    for id in ["spaces-open", "spaces-later"] {
        let b = &debug["buttons"][id];
        let [x, y, w, h] = [0, 1, 2, 3].map(|i| b[i].as_f64().unwrap_or(-1.0));
        check(
            &format!("{lang}: {id} fits the card"),
            x >= 0.0 && w > 0.0 && x + w <= width && y + h <= height,
            format!("{b} in {width}×{height}"),
        );
    }
    let snapshot = control.call("debugSnapshot", json!({ "displayId": stage }));
    match snapshot {
        Ok(snapshot) => {
            let file = out().join(format!("spacescard-{lang}.png"));
            let data = base64::engine::general_purpose::STANDARD
                .decode(snapshot["data"].as_str().unwrap_or_default())?;
            std::fs::write(&file, data)?;
            println!("  captured {}", file.display());
        }
        Err(e) => {
            check(
                &format!("{lang}: the stage shows the card"),
                false,
                format!("{e:#}"),
            );
        }
    }
    control.call("debugShow", json!({ "surface": "spaces-card-later" }))?;
    sleep_ms(500);
    let after = state()?;
    check(
        &format!("{lang}: Not Now hides the card, and the preview marks nothing seen"),
        card().is_none()
            && after["spaces"]["shown"] == false
            && after["spaces"]["wanted"] == false
            && noticed() == seen_before,
        after["spaces"].to_string(),
    );
    Ok(())
}
