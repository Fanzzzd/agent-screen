//! `launch_app` of a running app with no window open leaves the user's
//! front app in front, also when the app activates itself as it shows
//! the new window, as Finder's New Finder Window does. Before the fix,
//! Finder stayed the active app after the launch and the user's typing
//! went to it. Field starts outside `launch_app` with its window closed;
//! its File > New Window activates Field, then shows a window titled
//! "Field new". `probe fronts` lists every app that comes to the front
//! meanwhile, as `NSWorkspace` reports it. macOS reports an activation only
//! once it happened, so Field may hold the front for a few ms; the check
//! allows 300.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e launchfront
//!
//! Makes 1 display. Sets the e2e instance to Ask and puts its Autonomy
//! Mode back after. Field may show in front of your app for a moment.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, allow_on_your_screen, check, field_app, instance, json, now_ms, out,
    put_back_autonomy, run, set_autonomy_file, sh, sh_lenient, sleep_ms, start_test_app,
    stop_test_app, tool,
};
use anyhow::{Context, Result, bail};

/// How long Field may hold the front before Agent Screen hears of it.
const LONGEST_MS: u128 = 300;

fn main() -> ExitCode {
    if instance().is_none() {
        check(
            "runs on the e2e instance",
            false,
            "run with AGENTSCREEN_INSTANCE=e2e",
        );
        return ExitCode::FAILURE;
    }
    run(|| {
        stop_test_app();
        let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
        field_app()?;
        let mut pid = None;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test(&mut pid));
        if let Some(pid) = pid {
            sh_lenient("/bin/kill", &["-TERM", &format!("{pid}")]);
        }
        stop_test_app();
        put_back_autonomy(before);
        result
    })
}

/// The apps that came to the front: (epoch ms, pid, name).
fn fronts(output: &str) -> Vec<(u128, i64, String)> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            Some((
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next().unwrap_or_default().to_string(),
            ))
        })
        .collect()
}

fn test(pid: &mut Option<u64>) -> Result<()> {
    let client = McpClient::start(&[])?;
    let (field, state) = start_field()?;
    *pid = Some(field);
    check(
        "Field runs with its window closed",
        wait_state(&state, "0 0 0"),
        read(&state)?,
    );
    let id = client
        .call("create_display", json!({ "width": 1280, "height": 800 }))?
        .display_id()
        .context("display id")?;
    allow_on_your_screen(
        "Field",
        800,
        "Field's new window shows on the screen Field is active on until Agent Screen moves it",
    );
    let watch = std::process::Command::new(tool("probe")?)
        .args(["fronts", "30"])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    sleep_ms(500);
    let launched_at = now_ms();
    let launched = client.tool(
        "launch_app",
        json!({ "display_id": id, "app": out().join("Field.app").display().to_string() }),
    )?;
    // Field may also activate itself late: watch a while longer.
    sleep_ms(4000);
    let ended_at = now_ms();
    std::process::Command::new("/bin/kill")
        .arg(watch.id().to_string())
        .status()
        .ok();
    let output = String::from_utf8_lossy(&watch.wait_with_output()?.stdout).to_string();
    let seen = fronts(&output);
    let fronts_seen: Vec<String> = seen
        .iter()
        .map(|(at, pid, name)| {
            let after = if *at >= launched_at {
                format!("+{}", at - launched_at)
            } else {
                format!("-{}", launched_at - at)
            };
            format!("{name} ({pid}) at {after} ms")
        })
        .collect();
    check(
        "launch_app answers with Field's new window",
        !launched.is_error && launched.text().contains("Field new"),
        launched.text(),
    );
    let listed = client.call("list_windows", json!({ "display_id": id }))?;
    check(
        "the new window is on the display",
        listed.text().contains("Field new"),
        listed.text(),
    );
    let user = seen.first().map(|f| f.2.clone()).unwrap_or_default();
    // The longest Field stayed the front app, in ms.
    let held = seen
        .iter()
        .enumerate()
        .filter(|(_, (at, _, name))| *at >= launched_at && name == "Field")
        .map(|(i, (at, _, _))| seen.get(i + 1).map_or(ended_at, |next| next.0) - at)
        .max()
        .unwrap_or(0);
    check(
        "Field activated itself as its window showed",
        seen.iter().any(|f| f.2 == "Field"),
        format!(
            "{} front changes after launch_app: {}",
            seen.len(),
            fronts_seen.join(", ")
        ),
    );
    check(
        "the user's front app is in front again at once and stays",
        held < LONGEST_MS && user != "Field" && seen.last().is_some_and(|f| f.2 == user),
        format!("front before: {user}; Field held the front for {held} ms"),
    );
    client.call("end_display", json!({ "display_id": id }))?;
    client.close();
    Ok(())
}

/// Start Field outside `launch_app` with its window closed and a New Window
/// item that activates it: its pid and the file its state ("minimized
/// hidden visible") goes to.
fn start_field() -> Result<(u64, PathBuf)> {
    let marker = format!("--launchfront-{}", std::process::id());
    let out_file = out().join("launchfront.txt");
    let state = out_file.with_extension("txt.away");
    std::fs::remove_file(&state).ok();
    let mut args: Vec<String> = ["-n", "-g", "-j"].map(String::from).to_vec();
    for e in [
        "FIELD_AWAY=close".to_string(),
        "FIELD_NEW_WINDOW=activate".into(),
        format!("FIELD_OUT={}", out_file.display()),
        "FIELD_LIFETIME_MS=120000".into(),
    ] {
        args.push("--env".into());
        args.push(e);
    }
    args.push(out().join("Field.app").display().to_string());
    args.push("--args".into());
    args.push(marker.clone());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    sh("/usr/bin/open", &refs)?;
    for _ in 0..50 {
        let found = sh_lenient("/usr/bin/pgrep", &["-f", "--", &marker]);
        if let Some(pid) = found.lines().next().and_then(|l| l.trim().parse().ok()) {
            read(&state)?;
            return Ok((pid, state));
        }
        sleep_ms(100);
    }
    bail!("Field with {marker} didn't start")
}

/// Wait up to 5 s for Field's state to read `want`.
fn wait_state(state: &Path, want: &str) -> bool {
    for _ in 0..50 {
        if read(state).is_ok_and(|s| s == want) {
            return true;
        }
        sleep_ms(100);
    }
    false
}

/// What Field wrote to `file`, once it has, trimmed.
fn read(file: &Path) -> Result<String> {
    for _ in 0..50 {
        if let Ok(text) = std::fs::read_to_string(file)
            && !text.trim().is_empty()
        {
            return Ok(text.trim().to_string());
        }
        sleep_ms(100);
    }
    bail!("Field wrote no {}", file.display())
}
