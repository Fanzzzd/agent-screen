//! After a crash, the next launch says so once and offers a report
//! (issue #379). The test app panics through `debugPanic`, and the panic
//! hook leaves a crash record; at the restart the crash card shows once
//! with the record, Report… puts the redacted crash on the Bug Report
//! Card and removes the record, and a later restart shows nothing. A card
//! left alone is dropped at the next launch. A kill with SIGKILL, past the
//! panic hook, shows the card too, and Dismiss drops it. A normal quit and
//! restart shows nothing. Nothing opens and nothing is sent: the report is
//! declined on the card. No display; the cards show on your screen for a
//! few seconds.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e crashreport

use std::path::PathBuf;
use std::process::ExitCode;

use agent_screen_tests::{
    Control, Value, card_of, check, cut, debug_pid, instance, json, listening, pid_i32, run,
    sleep_ms, start_test_app, stop_test_app, windows_of,
};
use anyhow::{Context, Result};

const ENV: &[(&str, &str)] = &[("AGENTSCREEN_LANG", "en")];

fn main() -> ExitCode {
    if instance().is_none() {
        agent_screen_tests::e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        let result = test();
        stop_test_app();
        result
    })
}

fn state(name: &str) -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join("Library/Application Support/Agent Screen")
        .join(format!("{name}-{}.json", instance().unwrap_or_default()))
}

fn read(path: &PathBuf) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn card() -> Result<Value> {
    Control::connect()?.call("debugCard", json!({}))
}

fn press(surface: &str) -> Result<Value> {
    Control::connect()?.call("debugShow", json!({ "surface": surface }))
}

/// A normal quit, then a start.
fn restart() -> Result<()> {
    stop_test_app();
    start_test_app(ENV)
}

/// Wait up to `ms` for `ok` on `debugCard`.
fn wait_card(ms: u64, ok: impl Fn(&Value) -> bool) -> Result<Value> {
    let mut last = card()?;
    for _ in 0..ms / 100 {
        if ok(&last) {
            break;
        }
        sleep_ms(100);
        last = card()?;
    }
    Ok(last)
}

/// The test app stops listening within 5 s.
fn wait_gone() -> bool {
    for _ in 0..50 {
        if !listening() {
            return true;
        }
        sleep_ms(100);
    }
    false
}

fn shown(c: &Value) -> bool {
    c["crash"]["shown"] == json!(true)
}

fn quiet(label: &str) -> Result<()> {
    // The card would drop a second after the start.
    sleep_ms(1500);
    let c = card()?;
    check(
        label,
        c["crash"]["pending"] == json!(false) && !shown(&c),
        c["crash"].to_string(),
    );
    Ok(())
}

#[expect(clippy::too_many_lines, reason = "one linear scenario")]
fn test() -> Result<()> {
    let home = std::env::var("HOME").unwrap_or_default();
    // A clean slate: a normal quit, and no crash left from an earlier run.
    stop_test_app();
    std::fs::remove_file(state("crash")).ok();
    start_test_app(ENV)?;
    quiet("no crash card after a clean start")?;
    let marker = read(&state("running"));
    check(
        "the running marker names this launch",
        marker.as_ref().and_then(|m| m["pid"].as_u64()) == debug_pid().map(u64::from),
        format!("{marker:?}"),
    );

    restart()?;
    quiet("a normal quit and restart show nothing")?;

    // A panic: the hook writes the record before anything else.
    Control::connect()?.send("debugPanic", json!({}))?;
    check("the panic stops the app", wait_gone(), "");
    sleep_ms(300);
    let record = read(&state("crash")).unwrap_or(Value::Null);
    check(
        "the panic hook leaves a crash record",
        record["kind"] == "panic"
            && record["message"] == "debugPanic"
            && record["location"]
                .as_str()
                .is_some_and(|l| l.starts_with("apps/macos/src/control/debug/mod.rs:"))
            && record["frames"].as_array().is_some_and(|f| {
                f.first()
                    .and_then(Value::as_str)
                    .is_some_and(|top| top.contains("control::debug"))
            })
            && record["version"].is_string(),
        cut(&record.to_string(), 400),
    );
    check(
        "the record names no home folder and no file path",
        !record.to_string().contains(&home) && !record.to_string().contains(" at /"),
        cut(&record.to_string(), 400),
    );

    start_test_app(ENV)?;
    let pid = debug_pid().context("no test app")?;
    let c = wait_card(5000, shown)?;
    check(
        "the next launch shows the crash card with the record",
        shown(&c) && c["crash"]["record"]["message"] == "debugPanic",
        c["crash"].to_string(),
    );
    let window = card_of(pid, 320.0);
    check(
        "the card drops at the Help Card's width",
        window.is_some(),
        format!("{:?}", windows_of(pid)),
    );
    check(
        "the card marks the record as shown",
        read(&state("crash")).is_some_and(|r| r["shown"] == json!(true)),
        "",
    );

    // Report…: the crash waits on the Bug Report Card, redacted.
    press("crash-card-report")?;
    let c = wait_card(10_000, |c| c["report"]["shown"].is_number())?;
    let body = c["report"]["body"].as_str().unwrap_or_default().to_string();
    check(
        "Report… puts the crash on the Bug Report Card",
        c["report"]["agent"] == "Agent Screen"
            && c["report"]["title"]
                .as_str()
                .is_some_and(|t| t.starts_with("Agent Screen quit unexpectedly"))
            && body.contains("debugPanic")
            && body.contains("apps/macos/src/control/debug/mod.rs:")
            && body.contains("control::debug::handle"),
        cut(&c["report"].to_string(), 600),
    );
    check(
        "the report names no home folder",
        !body.contains(&home),
        cut(&body, 600),
    );
    check(
        "Report… hides the crash card and removes the record",
        !shown(&c) && c["crash"]["pending"] == json!(false) && !state("crash").exists(),
        c["crash"].to_string(),
    );
    // Never sent: Not Now on the Bug Report Card.
    press("report-card-later")?;
    let c = wait_card(2000, |c| c["report"]["shown"].is_null())?;
    check(
        "Not Now drops the report unsent",
        c["report"]["shown"].is_null() && c["report"]["pending"] == json!(0),
        c["report"].to_string(),
    );

    restart()?;
    quiet("after Report…, a restart shows nothing")?;

    // A crash card left alone shows once: the next launch drops it.
    Control::connect()?.send("debugPanic", json!({}))?;
    check("the second panic stops the app", wait_gone(), "");
    sleep_ms(300);
    start_test_app(ENV)?;
    let c = wait_card(5000, shown)?;
    check("the card shows for the second panic", shown(&c), "");
    restart()?;
    quiet("a card left alone doesn't come back")?;
    check(
        "the next launch drops the record it showed",
        !state("crash").exists(),
        "",
    );

    // A kill past the panic hook: the marker stays and its process is gone.
    let pid = debug_pid().context("no test app")?;
    // SAFETY: a signal to this checkout's test app.
    unsafe { libc::kill(pid_i32(pid), libc::SIGKILL) };
    check("the kill stops the app", wait_gone(), "");
    start_test_app(ENV)?;
    let c = wait_card(5000, shown)?;
    check(
        "a kill shows the crash card too",
        shown(&c) && c["crash"]["record"]["kind"] == "unclean",
        c["crash"].to_string(),
    );
    press("crash-card-dismiss")?;
    let c = wait_card(2000, |c| !shown(c))?;
    check(
        "Dismiss hides the card, removes the record and files nothing",
        !shown(&c)
            && c["crash"]["pending"] == json!(false)
            && c["report"]["shown"].is_null()
            && !state("crash").exists(),
        c.to_string(),
    );
    restart()?;
    quiet("after Dismiss, a restart shows nothing")?;
    Ok(())
}
