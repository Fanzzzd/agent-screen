//! An Agent Display that ends with its window minimized to the Dock stays
//! for review, and is not recycled as a Spare (#453). The sweep counted
//! only windows on screen, so 600 ms after `end_display` it took the
//! display for empty and kept it as a Spare, the minimized window still
//! bound to it, for the next session's display of its size.
//!
//! 1. `launch_app` opens Field on the display; Field minimizes its window
//!    to the Dock, as the user's click on its minimize button would.
//! 2. `end_display` leaves the window on the display for review.
//! 3. Past the sweep, `displays.log` has no kept or released line for the
//!    display: it waits for review with its window.
//! 4. Field quits: the sweep removes the display within seconds, so a
//!    closed window doesn't hold it for good.
//!
//! Run it with `AGENTSCREEN_INSTANCE=e2e cargo e2e endedaway`.
//!
//! Makes 1 display. Field's window minimizes into your Dock for a moment;
//! no real pointer or keyboard input.

use std::io::Write;
use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, allow_on_your_screen, check, field_app, instance, json, kill_ours, our_binary, out,
    pid_of, run, sh, sleep_ms, start_test_app, stop_test_app, windows_of,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    if instance().is_none() {
        writeln!(std::io::stderr(), "run with AGENTSCREEN_INSTANCE=e2e").ok();
        return ExitCode::FAILURE;
    }
    run(|| {
        field_app()?;
        kill_ours(our_binary("Field"));
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test();
        kill_ours(our_binary("Field"));
        stop_test_app();
        result
    })
}

fn log() -> String {
    std::fs::read_to_string(
        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join("Library/Logs/Agent Screen/displays-e2e.log"),
    )
    .unwrap_or_default()
}

/// The lines since byte `from` that keep display `id` as a Spare, retire
/// it or release it: the sweep removed it.
fn removed(from: usize, id: u64) -> Vec<String> {
    log()
        .get(from..)
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            l.contains(&format!(" kept display={id} "))
                || l.contains(&format!(" released display={id} "))
        })
        .map(String::from)
        .collect()
}

fn test() -> Result<()> {
    let client = McpClient::start(&[])?;
    let id = client
        .call(
            "create_display",
            json!({ "title": "Ended away", "width": 1280, "height": 800 }),
        )?
        .display_id()
        .context("display id")?;
    allow_on_your_screen(
        "Field",
        150,
        "a new app's window shows where macOS puts it until Agent Screen moves it",
    );
    let launched = client.tool(
        "launch_app",
        json!({ "display_id": id, "app": out().join("Field.app").display().to_string() }),
    )?;
    check(
        "launch_app opens Field's window on the display",
        !launched.is_error && launched.text().contains("\"window\":{\"windowId\""),
        launched.text(),
    );
    let window = launched
        .text()
        .split("\"windowId\":")
        .nth(1)
        .and_then(|t| t.split(',').next())
        .unwrap_or_default()
        .to_string();
    let pid = pid_of(&our_binary("Field").to_string_lossy()).context("Field isn't running")?;

    // As the user's click on its minimize button: into the Dock.
    allow_on_your_screen(
        "Field",
        1000,
        "the minimize animation draws the window on its way to your Dock",
    );
    sh("/bin/kill", &["-HUP", &pid.to_string()])?;
    let mut minimized = false;
    for _ in 0..50 {
        if windows_of(pid).iter().all(|w| w.layer != 0) {
            minimized = true;
            break;
        }
        sleep_ms(100);
    }
    check(
        "Field's window is minimized: on no screen",
        minimized,
        format!("{:?}", windows_of(pid)),
    );
    // The Dock's animation ends and the window list catches up.
    sleep_ms(800);

    let from = log().len();
    let ended = client.call("end_display", json!({ "display_id": id }))?;
    check(
        "end_display leaves the minimized window on the display for review",
        !ended.is_error
            && ended
                .text()
                .contains(&format!("\"review\":[{{\"window_id\":{window}")),
        ended.text(),
    );
    // Past the sweep (600 ms) and a few of the app's ticks.
    sleep_ms(3500);
    let early = removed(from, id);
    check(
        "the display waits for review, not kept as a Spare or released",
        early.is_empty(),
        early.join("\n"),
    );

    // Field quits: its window closed, the display holds nothing.
    kill_ours(our_binary("Field"));
    let mut gone = Vec::new();
    for _ in 0..80 {
        gone = removed(from, id);
        if !gone.is_empty() {
            break;
        }
        sleep_ms(100);
    }
    check(
        "once Field quits, the sweep removes the display",
        !gone.is_empty(),
        if gone.is_empty() {
            "no kept or released line within 8 s".to_string()
        } else {
            gone.join("\n")
        },
    );
    client.close();
    Ok(())
}
