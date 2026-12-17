//! A failed Window Turn move ends the waiting `place_window` it was for
//! with the error (ADR 0030, #503), a move back to the session a window
//! was taken from included.
//!
//! Three sessions over MCP, each with one display, and Field:
//!
//! - A launches Field and reads it. C asks for it and waits in line;
//! - B takes it for a short visit (`expect_seconds: 10`), ahead of C;
//! - A asks for it back with `place_window`, and B says `done`, so the
//!   window is due back to A;
//! - `debugTurn`'s `failMoves: 2` fails that move and the next one, each
//!   before the window moves, and rolls each back as a failed placement.
//!   A's call answers the failure within a few seconds, not
//!   `window_pending` at its timeout. The move on to C fails too, and C's
//!   call answers that failure long before its timeout;
//! - C asks again and gets the window.
//!
//!     `AGENTSCREEN_INSTANCE=e2e cargo e2e turnfail`
//!
//! Makes exactly 3 displays, one at a time. No real pointer or keyboard
//! input.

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
    let tag = format!("--turnfail-{}", std::process::id());
    run(|| {
        stop_test_app();
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")])
            .and_then(|()| field_app().map(|_| ()))
            .and_then(|()| test(&tag));
        // Field goes before the app quits: a window left on a display the
        // quit removes would show on the user's screen until Field ends.
        sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "--", &tag]);
        let pattern = format!("{}-field", tag.trim_start_matches('-'));
        for _ in 0..30 {
            if pid_of(&pattern).is_none() {
                break;
            }
            sleep_ms(100);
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

fn test(tag: &str) -> Result<()> {
    let run = std::process::id();
    let session = |who: &str, client: &str| {
        let key = format!("turnfail-{who}-{run}");
        McpClient::start(&[
            ("CLAUDE_CODE_SESSION_ID", key.as_str()),
            ("E2E_CLIENT_NAME", client),
        ])
    };
    let holder = session("a", "Claude Code")?;
    let visitor = session("b", "Codex")?;
    let waiter = session("c", "Cursor")?;
    let a = holder
        .call("create_display", json!({ "title": "Holder" }))?
        .display_id()
        .context("A's display")?;
    let b = visitor
        .call("create_display", json!({ "title": "Visitor" }))?
        .display_id()
        .context("B's display")?;
    let c = waiter
        .call("create_display", json!({ "title": "Waiter" }))?
        .display_id()
        .context("C's display")?;

    sign_step("C waits and B takes Field for a short visit / C 排队，B 短暂借用");
    let launched = holder.call(
        "launch_app",
        json!({
            "display_id": a, "app": out().join("Field.app"),
            "arguments": [format!("{tag}-field")]
        }),
    )?;
    let window = launched
        .window()
        .context("launch_app gave no window")?
        .window_id;
    let pid = pid_of(&format!("{}-field", tag.trim_start_matches('-'))).context("Field's pid")?;
    check(
        "Field opens on A's display",
        within(5, || on(pid, window, a)),
        launched.text(),
    );
    holder.tool(
        "get_window_state",
        json!({ "display_id": a, "window_id": window }),
    )?;
    let waiting = waiter.begin(
        "place_window",
        json!({ "display_id": c, "window_id": window, "timeout_seconds": 25 }),
    )?;
    sleep_ms(800);
    let visit = visitor.tool(
        "place_window",
        json!({
            "display_id": b, "window_id": window,
            "expect_seconds": 10, "timeout_seconds": 10
        }),
    )?;
    check(
        "B's short visit takes Field ahead of C",
        !visit.is_error && within(5, || on(pid, window, b)),
        visit.text(),
    );

    sign_step("the move back to A fails / 归还失败");
    let started = Instant::now();
    let asking = holder.begin(
        "place_window",
        json!({ "display_id": a, "window_id": window, "timeout_seconds": 8 }),
    )?;
    sleep_ms(800);
    Control::connect()?.call("debugTurn", json!({ "failMoves": 2 }))?;
    let done = visitor.tool(
        "set_disposition",
        json!({ "display_id": b, "window_id": window, "turn": "done" }),
    )?;
    check("B says done", !done.is_error, done.text());
    let answer = asking.wait()?;
    let secs = started.elapsed().as_secs_f64();
    check(
        "A's place_window answers the failed return, not window_pending at its timeout",
        answer.is_error
            && !answer.text().contains("window_pending")
            && answer.text().contains("could not move")
            && secs < 6.0,
        format!("{secs:.1} s {}", answer.text()),
    );
    let failed = waiting.wait()?;
    let secs = started.elapsed().as_secs_f64();
    check(
        "C's place_window answers the failed move to it, not window_pending at its timeout",
        failed.is_error
            && !failed.text().contains("window_pending")
            && failed.text().contains("could not move")
            && secs < 10.0,
        format!("{secs:.1} s {}", failed.text()),
    );
    check(
        "Field stays on B's display after both failures",
        on(pid, window, b),
        "",
    );
    let got = waiter.tool(
        "place_window",
        json!({ "display_id": c, "window_id": window, "timeout_seconds": 10 }),
    )?;
    check(
        "C asks again and gets the window",
        !got.is_error && within(5, || on(pid, window, c)),
        got.text(),
    );

    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "--", tag]);
    sleep_ms(300);
    for (client, display) in [(&waiter, c), (&visitor, b), (&holder, a)] {
        client.call("end_display", json!({ "display_id": display }))?;
    }
    waiter.close();
    visitor.close();
    holder.close();
    Ok(())
}
