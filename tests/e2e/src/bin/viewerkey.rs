//! Force a synchronous Viewer repaint on key-window changes, then paste.
//! This is a staged keyboard regression and does not exercise the pointer.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e viewerkey
//!
//! Makes 2 displays: the stage and the one the Viewer shows.

use std::process::ExitCode;

use agent_screen_tests::{Control, check, debug_pid, json, open_stage, run_e2e_en, sleep_ms};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    run_e2e_en(test)
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let pid = debug_pid().context("no test app")?;
    open_stage(&control)?;
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": "viewerkey", "title": "Viewer key", "width": 900, "height": 600 }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(1200);
    // The first focus change makes the Viewer key for the first time; AppKit
    // draws synchronously only when it becomes key again.
    for round in 1..=3 {
        let focused = control.call(
            "debugViewerInput",
            json!({ "kind": "stageFocus", "key": 1 }),
        );
        sleep_ms(400);
        let alive = debug_pid() == Some(pid);
        check(
            &format!("the app is still running after focus change {round} takes the keyboard"),
            alive && focused.is_ok(),
            format!("{focused:?}"),
        );
        if !alive {
            return Ok(());
        }
    }
    // The focus changes took the display over. The user pastes into it: Command-V
    // straight after a focus change that took the keyboard back (issue #40).
    let typed = control.call("type", json!({ "displayId": id, "text": "x" }));
    check(
        "the focus changes took the display over",
        typed.is_err(),
        format!("{typed:?}"),
    );
    for round in 1..=3 {
        control.call(
            "debugViewerInput",
            json!({ "kind": "stageFocus", "key": 1 }),
        )?;
        let pasted = control.call(
            "debugViewerInput",
            json!({ "kind": "key", "code": 9, "command": 1 }),
        );
        sleep_ms(400);
        let alive = debug_pid() == Some(pid);
        check(
            &format!("the app is still running after paste {round} in the Takeover"),
            alive && pasted.is_ok(),
            format!("{pasted:?}"),
        );
        if !alive {
            return Ok(());
        }
    }
    let key = control.call("debugViewer", json!({}))?["key"].as_bool();
    check(
        "the Viewer is the key window",
        key == Some(true),
        format!("{key:?}"),
    );
    control.call(
        "endDisplay",
        json!({ "sessionKey": "viewerkey", "displayId": id }),
    )?;
    Ok(())
}
