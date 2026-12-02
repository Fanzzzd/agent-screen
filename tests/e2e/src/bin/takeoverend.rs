//! A Takeover the agent ends itself after a Done Signal (ADR 0027, #350).
//! An agent waits during a Takeover; the user collapsing the Viewer
//! (debugDoneSignal, no real Viewer) wakes the wait with
//! user_may_be_done and a screenshot, once. request_control with resume
//! and its signal_id then ends the Takeover and the Resumed card shows.
//! With the user's input a second before, the resume is refused; with no
//! signal, it asks the user instead; on a signal the user withdrew by
//! reopening the Viewer, it is refused as stale. A signal withdrawn while
//! a wait is on never stretches the wait past its timeout. After the
//! user's Keep to a Control Request, a resume on the signal the agent
//! heard is refused as kept and asks them nothing, no signal stands until
//! fresh input, and a Keep no wait heard answers the agent's next ask
//! without asking again. A held press is never idle, and the app moving
//! the Viewer off the display ends the press without a signal. A
//! request_help wait hears the idle signal, and a new Takeover puts the
//! card away. Captures the card under target/e2e. The card shows on the
//! user's screen for a few seconds; no pointer or keys.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e takeoverend

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Frame, McpClient, capture, check, debug_pid, instance, json, run, sleep_ms,
    start_test_app, windows_of,
};
use anyhow::{Context, Result};
use serde_json::Value;

fn main() -> ExitCode {
    if instance().is_none() {
        eprintln!("set AGENTSCREEN_INSTANCE");
        return ExitCode::FAILURE;
    }
    run(|| {
        start_test_app(&[])?;
        let pid = debug_pid().context("no test app")?;
        let control = Control::connect()?;
        let client =
            McpClient::start(&[("CLAUDE_CODE_SESSION_ID", ""), ("E2E_CLIENT_NAME", "Codex")])?;
        let display_id = client
            .call("create_display", json!({ "title": "Sign in" }))?
            .display_id()
            .context("create_display gave no display_id")?;
        let result = test(&control, &client, pid, display_id);
        let _ = control.call(
            "debugTakeover",
            json!({ "displayId": display_id, "active": false }),
        );
        let _ = client.call("end_display", json!({ "display_id": display_id }));
        client.close();
        drop(control);
        result
    })
}

fn test(control: &Control, client: &McpClient, pid: u32, display_id: u64) -> Result<()> {
    let takeover = |active: bool| {
        control.call(
            "debugTakeover",
            json!({ "displayId": display_id, "active": active }),
        )
    };
    let signal = |signal: &str, ago_ms: u64| -> Result<Value> {
        control.call(
            "debugDoneSignal",
            json!({ "displayId": display_id, "signal": signal, "agoMs": ago_ms }),
        )
    };
    let resumed =
        || -> Result<Value> { Ok(control.call("debugCard", json!({}))?["resumed"].clone()) };
    // The card: the app's 320-pt-wide window, if it is on screen.
    let card = || -> Option<Frame> {
        windows_of(pid)
            .into_iter()
            .find(|w| w.width == 320.0 && w.layer > 0)
    };
    let wait_shown = |shown: bool| -> Result<Value> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let r = resumed()?;
            if r["shown"] == shown || std::time::Instant::now() >= deadline {
                return Ok(r);
            }
            sleep_ms(50);
        }
    };
    let wait = |timeout: u64| json!({ "display_id": display_id, "timeout_seconds": timeout });
    let resume = |signal_id: &Value| {
        client.call(
            "request_control",
            json!({ "display_id": display_id, "resume": "The inbox shows, so the sign-in is done.", "signal_id": signal_id, "timeout_seconds": 1 }),
        )
    };

    // 1. The Viewer collapses during a Takeover: the wait hears it once.
    takeover(true)?;
    let quiet = signal("input", 6000)?;
    check(
        "input alone is no Done Signal",
        quiet["current"].is_null(),
        quiet.to_string(),
    );
    let waiting = client.begin("wait_for_control", wait(20))?;
    sleep_ms(600);
    signal("viewerClosed", 0)?;
    let r = waiting.wait()?;
    let image = r.content.iter().any(|c| c.kind == "image");
    check(
        "the wait returns user_may_be_done with a screenshot",
        r.get("state") == "user_may_be_done"
            && r.get("control") == "user"
            && r.get("signal") == "viewerClosed"
            && r.get("signal_id").is_u64()
            && image,
        r.text(),
    );
    let heard = r.get("signal_id").clone();
    let r = client.call("wait_for_control", wait(1))?;
    check(
        "the next wait doesn't hear the same signal again",
        r.get("control") == "user" && r.get("state").is_null(),
        r.text(),
    );

    // 2. The agent saw its step done: resume ends the Takeover.
    let r = resume(&heard)?;
    check(
        "resume ends the Takeover",
        r.get("control") == "agent" && r.get("resumed") == true,
        r.text(),
    );
    let r = client.call("wait_for_control", wait(1))?;
    check(
        "the agent has the display",
        r.get("control") == "agent",
        r.text(),
    );
    let shown = wait_shown(true)?;
    check(
        "the Resumed card shows with the agent's reason",
        shown["shown"] == true
            && shown["display"] == display_id
            && shown["agent"] == "Codex"
            && shown["reason"]
                .as_str()
                .is_some_and(|r| r.contains("inbox")),
        shown.to_string(),
    );
    if let Some(s) = card() {
        let lang = std::env::var("AGENTSCREEN_LANG").unwrap_or_else(|_| "system".into());
        // The picture is for the eye; a capture this shell can't make
        // fails no check.
        match capture(
            &format!("takeoverend-{lang}"),
            [s.x, s.y, s.width, s.height],
        ) {
            Ok(file) => println!("     card: {}", file.display()),
            Err(e) => println!("     card not captured: {e}"),
        }
    }
    control.call(
        "debugShow",
        json!({ "surface": "resumed-ok", "displayId": display_id }),
    )?;
    let gone = wait_shown(false)?;
    check(
        "OK puts the card away",
        gone["shown"] == false,
        gone.to_string(),
    );

    // 3. Input a second before the Viewer closed: no wait hears it yet,
    //    and a resume on it is refused.
    takeover(true)?;
    signal("input", 0)?;
    let closed = signal("viewerClosed", 0)?;
    let r = resume(&closed["signalId"])?;
    check(
        "resume within seconds of the user's input is refused",
        r.get("control") == "user"
            && r.get("resumed") == false
            && r.get("refused") == "recent_input",
        r.text(),
    );
    let r = client.call("wait_for_control", wait(1))?;
    check("the Takeover goes on", r.get("control") == "user", r.text());

    // 4. Input after the signal withdraws it: resume asks the user instead.
    signal("input", 6000)?;
    let r = resume(&closed["signalId"])?;
    check(
        "with no signal, resume asks the user with a Control Request",
        r.get("control") == "user" && r.get("resumed") == false && r.text().contains("no sign"),
        r.text(),
    );
    client.call(
        "request_control",
        json!({ "display_id": display_id, "withdraw": true }),
    )?;

    // 5. The user reopened the Viewer after the signal the agent heard:
    //    a later signal doesn't let the old one resume.
    let first = signal("viewerClosed", 0)?;
    let back = signal("viewerBack", 0)?;
    check(
        "reopening the Viewer withdraws the signal, idle included",
        back["current"].is_null(),
        back.to_string(),
    );
    let second = signal("viewerClosed", 0)?;
    let r = resume(&first["signalId"])?;
    check(
        "resume on a signal the user withdrew is refused as stale",
        r.get("control") == "user" && r.get("resumed") == false && r.get("refused") == "stale",
        format!("{} then {}: {}", first, second, r.text()),
    );

    // 6. A signal withdrawn while a wait is on: the wait ends at its own
    //    timeout, not a second later, whether or not it was looking.
    signal("viewerBack", 0)?;
    signal("input", 6000)?;
    let started = std::time::Instant::now();
    let waiting = client.begin("wait_for_control", wait(2))?;
    sleep_ms(1500);
    signal("viewerClosed", 0)?;
    signal("viewerBack", 0)?;
    let r = waiting.wait()?;
    let took = started.elapsed();
    check(
        "a signal withdrawn near the deadline doesn't stretch the wait",
        r.get("control") == "user"
            && r.get("state").is_null()
            && took < std::time::Duration::from_millis(2900),
        format!("{took:?}: {}", r.text()),
    );

    // 7. The user answers Keep to a Control Request: a resume on the
    //    signal the agent heard is refused as kept, and asks them nothing.
    let control_open = || -> Result<bool> {
        let r = client.call(
            "request_control",
            json!({ "display_id": display_id, "withdraw": true }),
        )?;
        Ok(r.get("withdrawn") == true)
    };
    let ask = |timeout: u64| {
        client.call(
            "request_control",
            json!({ "display_id": display_id, "reason": "Are you done signing in?", "timeout_seconds": timeout }),
        )
    };
    let keep = || {
        control.call(
            "debugShow",
            json!({ "surface": "card-keep-control", "displayId": display_id }),
        )
    };
    signal("viewerClosed", 0)?;
    let r = client.call("wait_for_control", wait(5))?;
    check(
        "the wait hears the signal before Keep",
        r.get("state") == "user_may_be_done",
        r.text(),
    );
    let heard = r.get("signal_id").clone();
    ask(1)?;
    keep()?;
    let r = resume(&heard)?;
    check(
        "after Keep, resume on the heard signal is refused as kept",
        r.get("control") == "user"
            && r.get("resumed") == false
            && r.get("refused") == "kept"
            && r.get("kept") == true
            && !r.text().contains("no sign"),
        r.text(),
    );
    check(
        "the refused resume opened no Control Request",
        !control_open()?,
        "",
    );
    let again = signal("viewerClosed", 0)?;
    check(
        "after Keep, the Viewer leaving is no signal before fresh input",
        again["current"].is_null(),
        again.to_string(),
    );
    signal("viewerBack", 0)?;
    signal("input", 6000)?;
    let fresh = signal("viewerClosed", 0)?;
    check(
        "fresh input after Keep lets a new signal stand",
        fresh["current"] == "viewerClosed" && fresh["signalId"] != heard,
        fresh.to_string(),
    );
    let r = resume(&heard)?;
    check(
        "the signal Keep withdrew stays kept while a new one stands",
        r.get("resumed") == false && r.get("refused") == "kept",
        r.text(),
    );

    // 8. The user answers Keep with no wait in place, as while the agent
    //    looks at a screenshot: its next ask hears the Keep at once, and
    //    they aren't asked again.
    let r = ask(5)?;
    check(
        "the ask's wait hears the new signal",
        r.get("state") == "user_may_be_done",
        r.text(),
    );
    keep()?;
    let started = std::time::Instant::now();
    let r = ask(5)?;
    check(
        "a Keep no wait heard answers the next ask at once",
        r.get("control") == "user"
            && r.get("kept") == true
            && started.elapsed() < std::time::Duration::from_secs(2),
        format!("{:?}: {}", started.elapsed(), r.text()),
    );
    check(
        "the user wasn't asked again after their Keep",
        !control_open()?,
        "",
    );
    let r = client.call("wait_for_control", wait(1))?;
    check(
        "the Keep is said once; the Takeover goes on",
        r.get("control") == "user" && r.get("kept").is_null(),
        r.text(),
    );

    // 9. A held press is never idle, however long. The app moving the
    //    Viewer off the display ends the press, with no Done Signal, and
    //    a press report that arrives after it holds nothing.
    signal("viewerBack", 0)?;
    let held = signal("press", 30_000)?;
    check(
        "no Done Signal while a press is held",
        held["current"].is_null() && held["held"] == true,
        held.to_string(),
    );
    let moved = signal("viewerMoved", 0)?;
    check(
        "the app moving the Viewer away ends the press, and signals nothing",
        moved["current"].is_null() && moved["held"] == false,
        moved.to_string(),
    );
    let late = signal("press", 0)?;
    check(
        "a press reported after the Viewer left holds nothing",
        late["held"] == false,
        late.to_string(),
    );
    signal("viewerBack", 0)?;
    signal("press", 30_000)?;
    let released = signal("release", 0)?;
    check(
        "the release starts the quiet over",
        released["current"].is_null() && released["held"] == false,
        released.to_string(),
    );
    takeover(false)?;

    // 10. request_help's wait hears the idle signal; a new Takeover puts
    //     the card away.
    let waiting = client.begin(
        "request_help",
        json!({ "display_id": display_id, "reason": "Sign in to your account.", "timeout_seconds": 20 }),
    )?;
    sleep_ms(600);
    takeover(true)?;
    signal("idle", 0)?;
    let r = waiting.wait()?;
    check(
        "request_help hears the idle signal",
        r.get("state") == "user_may_be_done" && r.get("signal") == "idle",
        r.text(),
    );
    let r = resume(r.get("signal_id"))?;
    check(
        "resume after the idle signal ends the Takeover",
        r.get("resumed") == true,
        r.text(),
    );
    check(
        "the card shows again",
        wait_shown(true)?["shown"] == true,
        "",
    );
    takeover(true)?;
    let gone = wait_shown(false)?;
    check(
        "a new Takeover puts the card away",
        gone["shown"] == false && gone["display"].is_null(),
        gone.to_string(),
    );
    takeover(false)?;
    Ok(())
}
