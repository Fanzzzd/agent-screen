//! With `OmniWM`'s External Claims on, a pop-up an app hides keeps no other
//! window waiting. `OmniWM` acknowledges no claim file with a window
//! Accessibility stops listing, and Outlook's suggestions, hidden but never
//! closed, kept every later launch from getting its window. Field starts
//! with such a pop-up here; Login opens after it is hidden.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e hiddenpopup
//!
//! Makes 1 display and takes 20 s. Skips without `OmniWM` and its External
//! Claims.

use std::process::ExitCode;
use std::time::Instant;

use agent_screen_tests::{
    McpClient, Value, check, field_app, json, kill_ours, login_app, our_binary, run_e2e,
    sh_lenient, skip, sleep_ms, start_test_app, stop_test_app, support_dir,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    if sh_lenient("/usr/bin/pgrep", &["-x", "OmniWM"]).is_empty()
        || !claims_folder().join("capability.json").exists()
    {
        skip("OmniWM isn't running with External Claims on");
    }
    run_e2e(|| {
        let (field, login) = (field_app()?, login_app()?);
        kill_fixtures();
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&field.to_string_lossy(), &login.to_string_lossy());
        kill_fixtures();
        stop_test_app();
        result
    })
}

fn kill_fixtures() {
    for name in ["Field", "Login"] {
        kill_ours(our_binary(name));
    }
}

fn claims_folder() -> std::path::PathBuf {
    support_dir()
        .with_file_name("com.barut.OmniWM")
        .join("external-claims")
}

/// How many of `pid`'s windows some claim file names.
fn claimed(pid: i64) -> usize {
    let files = fs_err::read_dir(claims_folder().join("v1/claims"));
    files
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| serde_json::from_slice::<Value>(&fs_err::read(file.path()).ok()?).ok())
        .filter_map(|claims| {
            let windows = claims["windows"].as_array()?;
            Some(windows.iter().filter(|w| w["ownerPID"] == pid).count())
        })
        .max()
        .unwrap_or(0)
}

fn test(field: &str, login: &str) -> Result<()> {
    let client = McpClient::start(&[])?;
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;
    let launched = client.call(
        "launch_app",
        json!({ "display_id": id, "app": field, "environment": { "FIELD_POPUP": "6000" } }),
    )?;
    launched.window().context("Field's window")?;
    let ours = our_binary("Field");
    let pid = sh_lenient("/usr/bin/pgrep", &["-f", &ours.to_string_lossy()]);
    let pid = pid.trim().parse::<i64>().context("Field's pid")?;
    sleep_ms(7_000);
    check(
        "Field's hidden pop-up is still claimed",
        claimed(pid) == 2,
        format!("{} claimed", claimed(pid)),
    );

    let started = Instant::now();
    let second = client.call("launch_app", json!({ "display_id": id, "app": login }))?;
    check(
        "an app launched after it gets its window",
        second.window().is_some(),
        format!("{:?}: {}", started.elapsed(), second.text()),
    );
    client.call("end_display", json!({ "display_id": id }))?;
    client.close();
    Ok(())
}
