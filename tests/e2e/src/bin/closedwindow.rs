//! A running app whose window the user closed comes back onto the display
//! by itself, in Ask mode and with no words from the user (#413): nothing
//! asks the user to click the app's Dock icon. Field starts outside
//! `launch_app`, hidden, and closes its window, as a chat app the user keeps
//! running does; a reopen shows the window again without activating Field.
//!
//! 1. `place_window` names Field on display A: Field reopens its window
//!    there.
//! 2. Field closes it again (SIGHUP) while A still has its record;
//!    `launch_app` names Field on display B: it reopens there, and A's
//!    record moves to B.
//! 3. Field closes it again while B has its record, and B ends with that
//!    record; `place_window` on A reopens it there.
//!
//! Each time the front app stays the same and the reply names the window.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e closedwindow
//!
//! Makes 2 displays, never more than 2 at once. Sets the e2e instance to
//! Ask and puts its Autonomy Mode back after.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, ToolResult, allow_on_your_screen, check, field_app, instance, json, out,
    put_back_autonomy, run, set_autonomy_file, sh, sh_lenient, sign_step, sleep_ms, snapshot,
    start_test_app, stop_test_app,
};
use anyhow::{Context, Result, bail};

fn main() -> ExitCode {
    if instance().is_none() {
        agent_screen_tests::e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        // A fresh instance reads the mode at launch.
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

fn test(pid: &mut Option<u64>) -> Result<()> {
    let client = McpClient::start(&[])?;
    sign_step("Field's window closed / Field 的窗口已关闭");
    let (field, state) = start_field()?;
    *pid = Some(field);
    check(
        "Field starts running with its window closed",
        wait_state(&state, "0 0 0"),
        read(&state)?,
    );
    // An app that started moments ago may still open its window by itself:
    // Agent Screen waits that out, as it would for a chat app at login.
    sign_step("waiting 30 s for Field to settle / 等 Field 启动完毕 30 秒");
    sleep_ms(31_000);
    let front = snapshot().front;

    let a = client
        .call(
            "create_display",
            json!({ "width": 1280, "height": 800, "new": true }),
        )?
        .display_id()
        .context("display A")?;
    // Field shows its closed window again at its old frame on your screen,
    // where no call can reach it first, until Agent Screen moves it.
    allow_on_your_screen(
        "Field",
        800,
        "a reopened window shows at its old frame until it moves",
    );
    let placed = client.tool("place_window", json!({ "display_id": a, "app": "Field" }))?;
    came("A, place_window", &client, a, &placed, &state, &front)?;

    // Closed again while A keeps the window's record.
    close(field, &state)?;
    let b = client
        .call(
            "create_display",
            json!({ "width": 1280, "height": 800, "new": true }),
        )?
        .display_id()
        .context("display B")?;
    let launched = client.tool(
        "launch_app",
        json!({ "display_id": b, "app": out().join("Field.app").display().to_string() }),
    )?;
    came("B, launch_app", &client, b, &launched, &state, &front)?;

    // A's record went to B with the reopen: B holds it now.
    let on_a = client.call("list_windows", json!({ "display_id": a }))?;
    check(
        "after B's reopen, A no longer lists the window",
        !on_a.text().contains("\"Field\""),
        on_a.text(),
    );
    // Closed again while B keeps the window's record, and B, the display
    // that holds that record, ends with it.
    close(field, &state)?;
    let ended = client.call("end_display", json!({ "display_id": b }))?;
    check("B ends holding the record", !ended.is_error, ended.text());
    let placed = client.tool("place_window", json!({ "display_id": a, "app": "Field" }))?;
    came(
        "A after B ended, place_window",
        &client,
        a,
        &placed,
        &state,
        &front,
    )?;

    client.call("end_display", json!({ "display_id": a }))?;
    client.close();
    Ok(())
}

/// Check that Field's window came onto display `id` from a closed state.
fn came(
    name: &str,
    client: &McpClient,
    id: u64,
    reply: &ToolResult,
    state: &Path,
    front: &str,
) -> Result<()> {
    // place_window says the window reopened; launch_app names the window.
    let said = if name.contains("launch_app") {
        "\"window\":{\"windowId\""
    } else {
        "\"reopened\":true"
    };
    check(
        &format!("{name}: the call succeeds, naming the window"),
        !reply.is_error && reply.text().contains(said),
        reply.text(),
    );
    check(
        &format!("{name}: nothing asks the user for a Dock click"),
        !reply.text().contains("Dock icon") && !reply.text().contains("Ask the user"),
        reply.text(),
    );
    check(
        &format!("{name}: Field's window shows"),
        wait_state(state, "0 0 1"),
        read(state)?,
    );
    let listed = client.call("list_windows", json!({ "display_id": id }))?;
    check(
        &format!("{name}: the window is on the display"),
        listed.text().contains("\"Field\""),
        listed.text(),
    );
    check(
        &format!("{name}: the front app stays {front:?}"),
        snapshot().front == front,
        snapshot().front,
    );
    Ok(())
}

/// Close Field's window, as the user's click on its close button would.
fn close(field: u64, state: &Path) -> Result<()> {
    sh("/bin/kill", &["-HUP", &field.to_string()])?;
    if !wait_state(state, "0 0 0") {
        bail!("Field's window didn't close: {}", read(state)?);
    }
    // The window list catches up.
    sleep_ms(300);
    Ok(())
}

/// Start Field outside `launch_app` with its window closed: its pid and the
/// file its state ("minimized hidden visible") goes to.
fn start_field() -> Result<(u64, PathBuf)> {
    let marker = format!("--closedwindow-{}", std::process::id());
    let out_file = out().join("closedwindow.txt");
    let state = out_file.with_extension("txt.away");
    std::fs::remove_file(&state).ok();
    let mut args: Vec<String> = ["-n", "-g", "-j"].map(String::from).to_vec();
    for e in [
        "FIELD_AWAY=close".to_string(),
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
