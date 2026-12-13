//! Refused parking never returns a usable Agent Display (#132).
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e parksafe
//!
//! One empty display, no app launches or pointer input. Fault injection
//! refuses verification after the real configuration, so it exercises the
//! failure path without deliberately leaving a display beside the user's.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, check, json, listening, online_display_bounds as online, run_e2e_only, skip, sleep_ms,
    with_test_app,
};
use anyhow::Result;

fn main() -> ExitCode {
    run_e2e_only(|| {
        if listening() {
            skip("the e2e instance is already running; this test needs its own startup settings");
        }
        with_test_app(&[("AGENTSCREEN_TEST_PARK_REFUSED", "1")], test)
    })
}

fn test() -> Result<()> {
    let before = online()?;
    let control = Control::connect()?;
    let reply = control.send(
        "createDisplay",
        json!({ "sessionKey": "parking-refused", "width": 1280, "height": 1600 }),
    )?;
    check(
        "unverified parking fails create_display instead of returning a display",
        reply.result.is_none()
            && reply.error.as_ref().is_some_and(|e| {
                e.code == "failed" && (e.message.contains("park") || e.message.contains("position"))
            }),
        format!("{reply:?}"),
    );
    // WindowServer removes a released virtual display asynchronously.
    let until = Instant::now() + Duration::from_secs(5);
    let after = loop {
        let after = online()?;
        if after == before || Instant::now() >= until {
            break after;
        }
        sleep_ms(100);
    };
    check(
        "the refused display is released and every existing display keeps its frame",
        after == before,
        format!("before {before:?}, after {after:?}"),
    );
    Ok(())
}
