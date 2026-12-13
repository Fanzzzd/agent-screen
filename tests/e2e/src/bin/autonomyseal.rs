//! The sealed Autonomy Mode (ADR 0036): the e2e instance's setting,
//! changed in its database behind the app's back, loads as Ask with both
//! switches off.
//!
//! - A sealed Auto with No restrictions on, its value edited in SQLite:
//!   Ask, both switches off, `seal` forged, Settings' notice, and the
//!   record sealed again as Ask.
//! - A sealed Ask put back over a newer sealed Auto: `seal` stale, Ask.
//! - A sealed Auto left alone: `seal` good, Auto.
//! - A sealed YOLO left alone: `seal` good, YOLO, and YOLO again at the
//!   next launch.
//! - A sealed Ask edited in SQLite to say YOLO with both switches on:
//!   `seal` forged, Ask, both switches off.
//! - Every launch, a debug build, makes no Keychain call.
//!
//! Quiet: no display, no window, no input. Restarts the e2e app six
//! times.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e autonomyseal

use std::process::ExitCode;

use agent_screen_model::autonomy::Setting;
use agent_screen_store::Sealed;
use agent_screen_tests::{
    Control, Value, check, e2e_sealer, e2e_store, instance, json, put_back_autonomy, run,
    set_autonomy_file, start_test_app, stop_test_app, stored_autonomy, support_dir,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        agent_screen_tests::e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        stop_test_app();
        let before = stored_autonomy();
        let result = forged()
            .and_then(|()| stale())
            .and_then(|()| good())
            .and_then(|()| yolo_good())
            .and_then(|()| yolo_forged());
        stop_test_app();
        put_back_autonomy(before);
        result
    })
}

fn setting(mode: &str, unrestricted: bool) -> Value {
    json!({
        "mode": mode,
        "protected": ["com.example.kept"],
        "allowUserDisplays": unrestricted,
        "unrestricted": unrestricted,
    })
}

fn db() -> Result<rusqlite::Connection> {
    rusqlite::Connection::open(support_dir().join("state-e2e.sqlite3"))
        .context("open the e2e store")
}

/// The autonomy row's value and seal.
fn row() -> Result<(String, Option<Vec<u8>>)> {
    Ok(db()?.query_row(
        "SELECT value, seal FROM record WHERE key = 'autonomy'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

fn put_row(value: &str, seal: Option<&[u8]>) -> Result<()> {
    db()?.execute(
        "UPDATE record SET value = ?1, seal = ?2 WHERE key = 'autonomy'",
        rusqlite::params![value, seal],
    )?;
    Ok(())
}

/// Launch the e2e app and read `debugAutonomy`, then quit it.
fn launch() -> Result<Value> {
    start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
    let state = Control::connect()?.call("debugAutonomy", json!({}));
    stop_test_app();
    state
}

fn restricted(state: &Value) -> bool {
    state["mode"] == "ask" && state["allowUserDisplays"] == false && state["unrestricted"] == false
}

fn no_keychain(case: &str, state: &Value) {
    check(
        &format!("{case}: a debug build seals with its file and never calls the Keychain"),
        state["sealer"] == "file" && state["keychainCalls"] == 0,
        format!(
            "sealer {} calls {}",
            state["sealer"], state["keychainCalls"]
        ),
    );
}

fn forged() -> Result<()> {
    set_autonomy_file(&setting("auto", true))?;
    let (value, seal) = row()?;
    check("the script's record is sealed", seal.is_some(), "");
    let edited = value.replace("\"com.example.kept\"", "\"com.example.other\"");
    put_row(&edited, seal.as_deref())?;
    let state = launch()?;
    check(
        "forged: an edited value loads as Ask with both switches off",
        restricted(&state),
        format!(
            "mode {} screens {} unrestricted {}",
            state["mode"], state["allowUserDisplays"], state["unrestricted"]
        ),
    );
    check(
        "forged: debugAutonomy reports the seal forged",
        state["seal"] == "forged",
        state["seal"].to_string(),
    );
    check(
        "forged: Settings says the setting couldn't be verified",
        state["notice"] == "Autonomy settings couldn't be verified and were reset to Ask.",
        state["notice"].to_string(),
    );
    let resealed = e2e_store()?.get_sealed::<Setting>(&e2e_sealer()?);
    check(
        "forged: the app sealed the reset setting again",
        matches!(&resealed, Sealed::Good(s) if !s.user_displays && !s.unrestricted
            && s.protected.contains("com.example.other")),
        format!("{resealed:?}"),
    );
    no_keychain("forged", &state);
    Ok(())
}

fn stale() -> Result<()> {
    set_autonomy_file(&setting("ask", false))?;
    let (old, old_seal) = row()?;
    set_autonomy_file(&setting("auto", false))?;
    put_row(&old, old_seal.as_deref())?;
    let state = launch()?;
    check(
        "stale: an older sealed row put back loads as Ask",
        restricted(&state),
        format!("mode {}", state["mode"]),
    );
    check(
        "stale: debugAutonomy reports the seal stale",
        state["seal"] == "stale",
        state["seal"].to_string(),
    );
    no_keychain("stale", &state);
    Ok(())
}

fn good() -> Result<()> {
    set_autonomy_file(&setting("auto", false))?;
    let state = launch()?;
    check(
        "good: a sealed Auto left alone loads as Auto",
        state["mode"] == "auto" && state["seal"] == "good" && state["notice"].is_null(),
        format!(
            "mode {} seal {} notice {}",
            state["mode"], state["seal"], state["notice"]
        ),
    );
    no_keychain("good", &state);
    Ok(())
}

fn yolo_good() -> Result<()> {
    set_autonomy_file(&setting("yolo", true))?;
    for launch_n in ["first", "next"] {
        let state = launch()?;
        check(
            &format!("yolo good: a sealed YOLO loads as YOLO at the {launch_n} launch"),
            state["mode"] == "yolo"
                && state["seal"] == "good"
                && state["allowUserDisplays"] == true
                && state["unrestricted"] == true
                && state["notice"].is_null(),
            format!(
                "mode {} seal {} screens {} unrestricted {} notice {}",
                state["mode"],
                state["seal"],
                state["allowUserDisplays"],
                state["unrestricted"],
                state["notice"]
            ),
        );
        no_keychain("yolo good", &state);
    }
    Ok(())
}

fn yolo_forged() -> Result<()> {
    set_autonomy_file(&setting("ask", false))?;
    let (_, seal) = row()?;
    let edited = setting("yolo", true).to_string();
    put_row(&edited, seal.as_deref())?;
    let state = launch()?;
    check(
        "yolo forged: a row edited to say YOLO loads as Ask with both switches off",
        restricted(&state),
        format!(
            "mode {} screens {} unrestricted {}",
            state["mode"], state["allowUserDisplays"], state["unrestricted"]
        ),
    );
    check(
        "yolo forged: debugAutonomy reports the seal forged",
        state["seal"] == "forged",
        state["seal"].to_string(),
    );
    let resealed = e2e_store()?.get_sealed::<Setting>(&e2e_sealer()?);
    check(
        "yolo forged: the app sealed Ask again",
        matches!(&resealed, Sealed::Good(s) if s.mode() == agent_screen_model::autonomy::Mode::Ask
            && !s.user_displays && !s.unrestricted),
        format!("{resealed:?}"),
    );
    no_keychain("yolo forged", &state);
    Ok(())
}
