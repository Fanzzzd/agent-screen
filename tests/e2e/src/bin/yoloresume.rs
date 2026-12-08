//! YOLO across Agent Screen's own update restart (ADR 0037), on the e2e
//! instance:
//!
//! - YOLO on, `AgentScreen quit --for-install`: the app quits saying YOLO
//!   comes back, and the relaunch is in YOLO with the YOLO Resumed card
//!   up. A ticket written meanwhile is removed by the card's Stop, which
//!   switches to Ask and takes the card down.
//! - YOLO on, a plain quit: the relaunch is in Ask, YOLO ended on a
//!   restart, and the stopped ticket's row, put back, is refused stale.
//! - The consumed ticket's row, put back: refused stale.
//! - A sealed ticket 121 s old over a sealed Auto: Auto, refused expired.
//!
//! Quiet: the cards and Settings show on a stage display, one at a time,
//! never on your screen (`AGENTSCREEN_LAUNCH_CARDS_ON_STAGE`). Makes 2
//! displays, one after the other, and restarts the e2e app five times.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e yoloresume

use std::process::ExitCode;

use agent_screen_model::autonomy::Setting;
use agent_screen_model::yolo_resume::Ticket;
use agent_screen_store::Sealed;
use agent_screen_tests::{
    Control, Value, binary_of, check, debug_app, e2e_sealer, e2e_store, instance, json, listening,
    open_stage, put_back_autonomy, run, set_autonomy_file, sleep_ms, start_test_app, stop_test_app,
    stored_autonomy, support_dir,
};
use anyhow::{Context, Result, bail};

const ENV: &[(&str, &str)] = &[
    ("AGENTSCREEN_LANG", "en"),
    ("AGENTSCREEN_LAUNCH_CARDS_ON_STAGE", "1"),
];

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        stop_test_app();
        let before = stored_autonomy();
        let _ = remove_ticket();
        let result = test();
        stop_test_app();
        let _ = remove_ticket();
        put_back_autonomy(before);
        result
    })
}

fn db() -> Result<rusqlite::Connection> {
    rusqlite::Connection::open(support_dir().join("state-e2e.sqlite3"))
        .context("open the e2e store")
}

type Row = (String, Option<Vec<u8>>);

/// The ticket's row: value and seal.
fn ticket_row() -> Result<Option<Row>> {
    let found = db()?.query_row(
        "SELECT value, seal FROM record WHERE key = 'yolo-resume'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    );
    match found {
        Ok(row) => Ok(Some(row)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn put_ticket_row((value, seal): &Row) -> Result<()> {
    db()?.execute(
        "INSERT INTO record (key, value, seal, updated_ms) VALUES ('yolo-resume', ?1, ?2, 0)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, seal = excluded.seal",
        rusqlite::params![value, seal],
    )?;
    Ok(())
}

fn remove_ticket() -> Result<()> {
    db()?.execute("DELETE FROM record WHERE key = 'yolo-resume'", [])?;
    Ok(())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn autonomy(control: &Control) -> Result<Value> {
    control.call("debugAutonomy", json!({}))
}

fn card(control: &Control) -> Result<Value> {
    Ok(control.call("debugCard", json!({}))?["yoloResumed"].clone())
}

fn show(control: &Control, surface: &str) -> Result<Value> {
    control.call("debugShow", json!({ "surface": surface }))
}

/// YOLO on, as the user turns it on in Settings, which opens on the stage.
fn yolo_on(control: &Control) -> Result<()> {
    show(control, "autonomy-yolo")?;
    show(control, "autonomy-yolo-confirm")?;
    let state = autonomy(control)?;
    if state["mode"] != "yolo" {
        bail!("YOLO didn't turn on: mode {}", state["mode"]);
    }
    Ok(())
}

/// Launch the e2e app and read `debugAutonomy`, then quit it.
fn launch() -> Result<Value> {
    start_test_app(ENV)?;
    let state = autonomy(&Control::connect()?);
    stop_test_app();
    state
}

fn summary(state: &Value) -> String {
    format!(
        "mode {} yoloEnded {} resumed {} outcome {}",
        state["mode"], state["yoloEnded"], state["resumed"], state["resumeOutcome"]
    )
}

fn test() -> Result<()> {
    let consumed = update_restart()?;
    let stopped = resumed_then_stopped(&consumed)?;
    stop_test_app();
    // The stopped ticket's row goes back before the next launch.
    put_ticket_row(&stopped)?;
    plain_quit()?;
    replayed(&consumed)?;
    expired(&consumed)?;
    Ok(())
}

/// YOLO on, then quit for an install through the CLI. Returns the
/// ticket's row as it was before the relaunch.
fn update_restart() -> Result<Row> {
    start_test_app(ENV)?;
    let control = Control::connect()?;
    open_stage(&control)?;
    yolo_on(&control)?;
    let out = std::process::Command::new(binary_of(&debug_app()))
        .args(["quit", "--for-install"])
        .output()
        .context("run AgentScreen quit --for-install")?;
    let said = String::from_utf8_lossy(&out.stdout).to_string();
    check(
        "quit --for-install: exits 0 once the app quit, saying YOLO comes back",
        out.status.success() && said.contains("YOLO comes back") && !listening(),
        format!(
            "status {} stdout {said:?} stderr {:?}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ),
    );
    for _ in 0..50 {
        if !listening() {
            break;
        }
        sleep_ms(100);
    }
    let row = ticket_row()?.context("no ticket after quit --for-install")?;
    let ticket = Ticket::from_json(&row.0);
    check(
        "the quit left a sealed ticket for this boot and session",
        row.1.is_some()
            && ticket
                .as_ref()
                .is_some_and(|t| !t.boot.is_empty() && !t.session.is_empty()),
        format!("{ticket:?}"),
    );
    Ok(row)
}

/// The relaunch after the install: YOLO, the card held for the stage, then
/// on it. A ticket written meanwhile goes with the card's Stop. Then YOLO
/// on again and a plain quit. Returns the stopped ticket's row.
fn resumed_then_stopped(consumed: &Row) -> Result<Row> {
    start_test_app(ENV)?;
    let control = Control::connect()?;
    let state = autonomy(&control)?;
    check(
        "update restart: the relaunch is in YOLO, resumed from the install's ticket",
        state["mode"] == "yolo"
            && state["resumed"] == true
            && state["resumeOutcome"] == "resumed"
            && state["resumeReason"] == "install"
            && state["yoloEnded"].is_null()
            && state["seal"] == "good",
        summary(&state),
    );
    check(
        "update restart: the launch consumed the ticket",
        ticket_row()?.is_none(),
        "",
    );
    let held = card(&control)?;
    check(
        "the YOLO Resumed card waits for the stage",
        held["pending"] == true && held["shown"] == false && held["preview"] == false,
        held.to_string(),
    );
    open_stage(&control)?;
    sleep_ms(300);
    let up = card(&control)?;
    check(
        "the YOLO Resumed card shows on the stage",
        up["shown"] == true && up["pending"] == true,
        up.to_string(),
    );

    // A ticket as the app would write one now, then the card's Stop.
    let mut ticket = Ticket::from_json(&consumed.0).context("the consumed ticket")?;
    ticket.issued_ms = now_ms();
    if !e2e_store()?.put_sealed(&ticket, &e2e_sealer()?) {
        bail!("couldn't write a ticket");
    }
    let written = ticket_row()?.context("the written ticket")?;
    show(&control, "yolo-resumed-stop")?;
    let state = autonomy(&control)?;
    let gone = card(&control)?;
    check(
        "Stop on the card switches to Ask and takes the card down",
        state["mode"] == "ask"
            && state["yoloEnded"] == "stopped"
            && gone["shown"] == false
            && gone["pending"] == false,
        format!("{} card {gone}", summary(&state)),
    );
    // The retire runs off the main thread, at most 100 ms behind.
    let mut row = ticket_row()?;
    for _ in 0..20 {
        if row.is_none() {
            break;
        }
        sleep_ms(100);
        row = ticket_row()?;
    }
    check(
        "Stop removes a ticket written before it",
        row.is_none(),
        format!("{row:?}"),
    );

    yolo_on(&control)?;
    let refused = control.send("debugShow", json!({ "surface": "yolo-resumed-ok" }))?;
    check(
        "the card's buttons answer only while it is up",
        refused.error.is_some(),
        format!("{:?}", refused.error),
    );
    Ok(written)
}

/// YOLO was on at a plain quit; the stopped ticket's row is back.
fn plain_quit() -> Result<()> {
    let state = launch()?;
    check(
        "plain quit: the relaunch is in Ask, YOLO ended on a restart",
        state["mode"] == "ask" && state["yoloEnded"] == "restarted" && state["resumed"] == false,
        summary(&state),
    );
    check(
        "a ticket Stop removed, put back, is refused stale",
        state["resumeOutcome"] == "stale",
        summary(&state),
    );
    check("the stale ticket is consumed", ticket_row()?.is_none(), "");
    Ok(())
}

/// The consumed ticket's row put back.
fn replayed(consumed: &Row) -> Result<()> {
    put_ticket_row(consumed)?;
    let state = launch()?;
    check(
        "replay: the consumed ticket put back is refused stale",
        state["mode"] == "ask" && state["resumed"] == false && state["resumeOutcome"] == "stale",
        summary(&state),
    );
    Ok(())
}

/// A sealed ticket 121 s old over a sealed Auto.
fn expired(consumed: &Row) -> Result<()> {
    set_autonomy_file(&json!({
        "mode": "auto",
        "protected": [],
        "yoloEnded": "restarted",
        "allowUserDisplays": false,
        "unrestricted": false,
    }))?;
    let mut ticket = Ticket::from_json(&consumed.0).context("the consumed ticket")?;
    ticket.issued_ms = now_ms() - 121_000;
    if !e2e_store()?.put_sealed(&ticket, &e2e_sealer()?) {
        bail!("couldn't write the old ticket");
    }
    let state = launch()?;
    check(
        "expired: a ticket 121 s old leaves the stored Auto",
        state["mode"] == "auto"
            && state["seal"] == "good"
            && state["resumed"] == false
            && state["resumeOutcome"] == "expired",
        summary(&state),
    );
    let setting = e2e_store()?.get_sealed::<Setting>(&e2e_sealer()?);
    check(
        "expired: the record never says YOLO",
        matches!(&setting, Sealed::Good(s) if !s.yolo),
        format!("{setting:?}"),
    );
    Ok(())
}
