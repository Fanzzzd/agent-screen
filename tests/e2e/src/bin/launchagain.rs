//! `launch_app` on an app that already runs on the display, with the same
//! arguments, as an agent that lost track of its window does (issue #29).
//! The Electron fixture allows one instance, as packaged Electron apps do:
//! the second one quits at once. The call must not answer "did not start".
//! An app that quits as it starts, with no other instance, fails saying so.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e launchagain

use std::process::ExitCode;

use agent_screen_tests::{
    Control, allow_on_your_screen, check, e2e_main, e2e_println, fixture, json, menu_choice_app,
    require_electron, run, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::Result;
use serde_json::Value;

fn main() -> ExitCode {
    e2e_main(|| {
        let electron = require_electron();
        run(|| {
            allow_on_your_screen(
                "Electron",
                800,
                "Electron brings itself to the front as its first window shows, which shows the app Agent Screen started hidden, and answers no accessibility call for about 0.5 s after (AXRole on it took 508 ms), so nothing can move the window sooner",
            );
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            let mut pids = Vec::new();
            let result = test(&electron, &mut pids);
            for pid in pids {
                kill(pid);
            }
            stop_test_app();
            result
        })
    })
}

/// Only the instances this script started: another script's may run.
fn kill(pid: i64) {
    std::process::Command::new("/bin/kill")
        .arg(pid.to_string())
        .status()
        .ok();
}

fn launch(control: &Control, id: &Value, electron: &std::path::Path) -> Result<Value> {
    control.call(
        "launchApp",
        json!({
            "displayId": id,
            "app": electron.to_str(),
            "arguments": [fixture("electron").to_str()],
            "environment": { "HARNESS_SINGLE": "1" },
        }),
    )
}

fn test(electron: &std::path::Path, pids: &mut Vec<i64>) -> Result<()> {
    let control = Control::connect()?;
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": "launchagain", "title": "Launch again", "width": 1280, "height": 800 }),
    )?;
    let id = display["displayId"].clone();
    let first = launch(&control, &id, electron);
    let first_pid = first.as_ref().ok().and_then(|f| f["pid"].as_i64());
    pids.extend(first_pid);
    check(
        "the first launch starts the app",
        first_pid.is_some(),
        format!("{first:?}"),
    );
    sleep_ms(1000);
    let started = std::time::Instant::now();
    let again = launch(&control, &id, electron);
    let took = started.elapsed().as_millis();
    if let Some(pid) = again.as_ref().ok().and_then(|a| a["pid"].as_i64()) {
        pids.push(pid);
    }
    e2e_println!("second launch in {took} ms: {again:?}");
    let error = again
        .as_ref()
        .err()
        .map(|e| format!("{e:#}"))
        .unwrap_or_default();
    check(
        "launching it again doesn't say it did not start",
        !error.contains("did not start"),
        format!("{again:?}"),
    );
    check(
        "launching it again answers with the running app's window, or says it is already running",
        again.as_ref().is_ok_and(|a| !a["window"].is_null()) || error.contains("already running"),
        format!("{again:?}"),
    );
    for seconds in ["1", "6"] {
        let quits = control.call(
            "launchApp",
            json!({
                "sessionKey": "launchagain",
                "displayId": id,
                "app": menu_choice_app()?,
                "environment": { "MENU_QUIT": seconds },
            }),
        );
        check(
            &format!("an app that quits {seconds} s after it starts fails saying so"),
            quits
                .as_ref()
                .is_err_and(|e| format!("{e:#}").contains("quit as it started")),
            format!("{quits:?}"),
        );
    }
    control
        .call(
            "endDisplay",
            json!({ "sessionKey": "launchagain", "displayId": id }),
        )
        .ok();
    Ok(())
}
