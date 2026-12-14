//! A `place_window` call in a Window Turn line that another call of its
//! session replaces (ADR 0030, #500).
//!
//! Session A holds Field on its display; session B asks for it. B's first
//! display waits in line, then B's second display asks too. The first call
//! ends within 3 s, naming the second display, instead of waiting to its
//! timeout; A marks it free and it goes to the second display.
//! B's `turn: done` from its first display then fails, naming the second;
//! A's call for it answers that another session uses it, and `done` on the
//! second display brings it back to A (#542).
//!
//!     `AGENTSCREEN_INSTANCE=e2e cargo e2e turnplace`
//!
//! Makes exactly 3 displays, one at a time. No real pointer or keyboard
//! input; none of the user's windows moves.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, McpClient, check, field_app, instance, json, out, pid_of, probe, run, sh_lenient,
    sign_step, sleep_ms, start_test_app, stop_test_app, windows_of,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        check(
            "runs on the e2e instance",
            false,
            "run with AGENTSCREEN_INSTANCE=e2e",
        );
        return ExitCode::FAILURE;
    }
    let tag = format!("--turnplace-{}", std::process::id());
    run(|| {
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")])
            .and_then(|()| field_app().map(|_| ()))
            .and_then(|()| test(&tag));
        // Field goes before the app quits: a window left on a display the
        // quit removes would show on the user's screen until Field ends.
        sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "--", &tag]);
        for name in ["bounce", "field"] {
            let pattern = format!("{}-{name}", tag.trim_start_matches('-'));
            for _ in 0..30 {
                if pid_of(&pattern).is_none() {
                    break;
                }
                sleep_ms(100);
            }
        }
        stop_test_app();
        result
    })
}

/// A display's bounds in global points.
fn bounds_of(display: u64) -> Result<[f64; 4]> {
    let b: Vec<f64> = probe(&["bounds", &display.to_string()])?
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    anyhow::ensure!(b.len() == 4, "no bounds for display {display}");
    Ok([b[0], b[1], b[2], b[3]])
}

/// Whether window `window` of `pid` has its center on display `display`.
fn on(pid: u32, window: u64, display: u64) -> bool {
    let Ok([x, y, w, h]) = bounds_of(display) else {
        return false;
    };
    windows_of(pid).into_iter().any(|f| {
        let (cx, cy) = (f.x + f.width / 2.0, f.y + f.height / 2.0);
        f.id == window && cx >= x && cy >= y && cx < x + w && cy < y + h
    })
}

/// Whether `test` turns true within `seconds`.
fn within(seconds: u64, mut test: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        if test() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        sleep_ms(250);
    }
}

/// Whether display `holder` has `window` by turn, with no move under way.
fn settled(window: u64, holder: u64) -> bool {
    Control::connect()
        .and_then(|c| c.call("debugTurn", json!({})))
        .ok()
        .and_then(|t| t["slots"].as_array().cloned())
        .is_some_and(|slots| {
            slots
                .iter()
                .any(|s| s["windowId"] == window && s["holder"] == holder && s["moving"] == false)
        })
}

/// Launch Field on display `a` with `marker` and read it, so A uses it.
fn launch(holder: &McpClient, a: u64, marker: &str, env: &serde_json::Value) -> Result<u64> {
    let launched = holder.call(
        "launch_app",
        json!({
            "display_id": a, "app": out().join("Field.app"),
            "arguments": [marker], "environment": env
        }),
    )?;
    let window = launched
        .window()
        .context("launch_app gave no window")?
        .window_id;
    holder.tool(
        "get_window_state",
        json!({ "display_id": a, "window_id": window }),
    )?;
    Ok(window)
}

fn test(tag: &str) -> Result<()> {
    let run = std::process::id();
    let (key_a, key_b) = (format!("turnplace-a-{run}"), format!("turnplace-b-{run}"));
    let holder = McpClient::start(&[
        ("CLAUDE_CODE_SESSION_ID", key_a.as_str()),
        ("E2E_CLIENT_NAME", "Claude Code"),
    ])?;
    let asker = McpClient::start(&[
        ("CLAUDE_CODE_SESSION_ID", key_b.as_str()),
        ("E2E_CLIENT_NAME", "Codex"),
    ])?;
    let a = holder
        .call("create_display", json!({ "title": "Holder" }))?
        .display_id()
        .context("A's display")?;
    let b1 = asker
        .call("create_display", json!({ "title": "Asker" }))?
        .display_id()
        .context("B's display")?;
    let (b2, window, pid) = second_display_asks(&holder, &asker, a, b1, tag)?;
    done_on_the_wrong_display(&holder, &asker, a, (b1, b2), window, pid)?;
    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "--", tag]);
    sleep_ms(300);
    asker.call("end_display", json!({ "display_id": b2 }))?;
    asker.call("end_display", json!({ "display_id": b1 }))?;
    holder.call("end_display", json!({ "display_id": a }))?;
    asker.close();
    holder.close();
    Ok(())
}

/// B's first display waits in line, its second display asks, and the first
/// call ends naming the second (#500). Returns the second display, the
/// window and its pid.
fn second_display_asks(
    holder: &McpClient,
    asker: &McpClient,
    a: u64,
    b1: u64,
    tag: &str,
) -> Result<(u64, u64, u32)> {
    sign_step("a second display of the session asks / 同一会话的第二个显示器请求");
    let b2 = asker
        .call(
            "create_display",
            json!({ "title": "Asker second", "new": true }),
        )?
        .display_id()
        .context("B's second display")?;
    check(
        "B has a second display",
        b2 != b1 && b2 != a,
        format!("{b1} {b2}"),
    );
    let marker = format!("{tag}-field");
    let window = launch(
        holder,
        a,
        &marker,
        &json!({ "FIELD_DISPLAY": a.to_string(), "FIELD_LIFETIME_MS": "90000" }),
    )?;
    let pid = pid_of(marker.trim_start_matches('-')).context("Field's pid")?;
    check(
        "Field opens on A's display",
        within(5, || on(pid, window, a)),
        format!("window {window}"),
    );
    let waiting = asker.begin(
        "place_window",
        json!({ "display_id": b1, "window_id": window, "timeout_seconds": 20 }),
    )?;
    sleep_ms(1500);
    let second = asker.begin(
        "place_window",
        json!({ "display_id": b2, "window_id": window, "timeout_seconds": 20 }),
    )?;
    let asked = Instant::now();
    let replaced = waiting.wait()?;
    let ms = asked.elapsed().as_millis();
    check(
        "the first display's call ends within 3 s, naming the second display",
        replaced.is_error && ms < 3000 && replaced.text().contains(&format!("display {b2}")),
        format!("{ms} ms {}", replaced.text()),
    );
    let freed = holder.tool(
        "set_disposition",
        json!({ "display_id": a, "window_id": window, "turn": "free" }),
    )?;
    check("A marks it free", !freed.is_error, freed.text());
    let placed = second.wait()?;
    check(
        "the second display's call gets it",
        !placed.is_error && within(5, || on(pid, window, b2) && settled(window, b2)),
        placed.text(),
    );
    Ok((b2, window, pid))
}

/// Whether a move of `window` runs now, by its turn.
fn moving(window: u64) -> bool {
    Control::connect()
        .and_then(|c| c.call("debugTurn", json!({})))
        .ok()
        .and_then(|t| t["slots"].as_array().cloned())
        .is_some_and(|slots| {
            slots
                .iter()
                .any(|s| s["windowId"] == window && s["moving"] == true)
        })
}

/// B says `done` on its display that doesn't hold the window, and A asks
/// for it back while B still uses it on the other one (#542). The `done`
/// fails naming the display that holds it; A's call answers that another
/// session uses the window, not that it is moving; `done` on the right
/// display brings it back to A.
fn done_on_the_wrong_display(
    holder: &McpClient,
    asker: &McpClient,
    a: u64,
    (b1, b2): (u64, u64),
    window: u64,
    pid: u32,
) -> Result<()> {
    sign_step("done on the display that doesn't hold it / 在未持有窗口的显示器上说 done");
    asker.tool(
        "get_window_state",
        json!({ "display_id": b2, "window_id": window }),
    )?;
    let wrong = asker.tool(
        "set_disposition",
        json!({ "display_id": b1, "window_id": window, "turn": "done" }),
    )?;
    check(
        "done on the other display fails, naming the display that has the window",
        wrong.is_error && wrong.text().contains(&format!("display {b2}")),
        wrong.text(),
    );
    let asking = holder.begin(
        "place_window",
        json!({ "display_id": a, "window_id": window, "timeout_seconds": 8 }),
    )?;
    let until = Instant::now() + Duration::from_secs(7);
    let mut moved = false;
    while Instant::now() < until {
        moved |= moving(window);
        sleep_ms(250);
    }
    let pending = asking.wait()?;
    check(
        "A's call says another session uses it, not that it is moving",
        pending.is_error
            && pending.text().contains("with another agent session")
            && !pending.text().contains("is moving to your display")
            && !moved,
        format!("moved {moved}: {}", pending.text()),
    );
    let done = asker.tool(
        "set_disposition",
        json!({ "display_id": b2, "window_id": window, "turn": "done" }),
    )?;
    check("done on the right display", !done.is_error, done.text());
    let back = holder.tool(
        "place_window",
        json!({ "display_id": a, "window_id": window, "timeout_seconds": 20 }),
    )?;
    check(
        "the window comes back to A",
        !back.is_error && within(5, || on(pid, window, a) && settled(window, a)),
        back.text(),
    );
    Ok(())
}
