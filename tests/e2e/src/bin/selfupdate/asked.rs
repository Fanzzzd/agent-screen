//! The cases of an update the user asks for: the Update card shows each step
//! until the user closes it.

use super::{BUNDLE_ID, Bench, Debug, Frozen, OWNER, Server, wait_state};
use agent_screen_model::update::Channel;
use agent_screen_tests::{Value, allow_on_your_screen, check, json, sleep_ms};
use anyhow::Result;

fn at(stage: &str) -> impl Fn(&Value) -> bool + '_ {
    move |state| state["card"]["stage"] == stage && state["card"]["shown"] == true
}

fn reaches(app: &Debug, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let state = wait_state(&app.control, &ok);
    check(
        what,
        ok(&state),
        format!("{state}\n{}", Bench::log(&app.app)),
    );
    state
}

fn check_still_shown(app: &Debug, stage: &str) -> Result<()> {
    sleep_ms(3000);
    let state = app.control.call("debugUpdateState", json!({}))?;
    check(
        &format!("the card stays at {stage} until the user answers"),
        at(stage)(&state),
        state.to_string(),
    );
    Ok(())
}

/// Check for Updates… with 0.0.2 out by then, up to the offer.
fn offered<'a>(bench: &'a Bench, name: &str, watch: &str) -> Result<(Server, Debug<'a>)> {
    allow_on_your_screen(OWNER, 90_000, "the Update card");
    let server = bench.serve_slowly()?;
    let app = Debug::launch(
        bench,
        name,
        Channel::Stable,
        &["0.0.1", "0.0.2", "0.0.3"],
        watch,
    )?;
    app.show("update-menu-check")?;
    reaches(
        &app,
        "with nothing newer, the card says so",
        at("up-to-date"),
    );
    check_still_shown(&app, "up-to-date")?;
    app.publish("0.0.2")?;
    app.show("update-menu-check")?;
    reaches(&app, "the card offers 0.0.2", at("available"));
    Ok((server, app))
}

pub(super) fn asked(bench: &Bench) -> Result<()> {
    let (_server, app) = offered(bench, "asked", "2")?;
    check_still_shown(&app, "available")?;
    app.show("update-card-accept")?;
    reaches(&app, "Update shows the download", |s| {
        at("downloading")(s) && s["card"]["percent"].as_u64().is_some_and(|p| p > 20)
    });
    reaches(&app, "then the ready card, for the install watch", |s| {
        s["pending"] == "0.0.2" && s["card"]["showing"] == "0.0.2" && s["card"]["shown"] == true
    });
    app.installs("and it installs by itself with no display in use", "0.0.2");
    Ok(())
}

pub(super) fn joined(bench: &Bench) -> Result<()> {
    allow_on_your_screen(OWNER, 90_000, "the Update card");
    let _server = bench.serve_slowly()?;
    let app = Debug::launch(bench, "joined", Channel::Stable, &["0.0.2"], "100000")?;
    app.downloads();
    app.show("update-menu-check")?;
    reaches(
        &app,
        "the card joins a download that began by itself",
        at("downloading"),
    );
    app.show("update-card-later")?;
    reaches(
        &app,
        "closed, it comes back when the update is ready, told before or not",
        |s| s["pending"] == "0.0.2" && s["card"]["shown"] == true,
    );
    app.press_restart("update-card-restart")?;
    app.installs("Restart to Update on the card installs it", "0.0.2");
    Ok(())
}

pub(super) fn cancelled(bench: &Bench) -> Result<()> {
    let (_server, app) = offered(bench, "cancelled", "100000")?;
    app.show("update-card-accept")?;
    reaches(&app, "the download shows", at("downloading"));
    app.show("update-card-cancel")?;
    sleep_ms(5000);
    reaches(&app, "Cancel ends the download and closes the card", |s| {
        s["pending"].is_null() && s["card"]["stage"].is_null() && s["card"]["shown"] == false
    });
    fs_err::remove_file(bench.dir.join("feed/0.0.2.dmg"))?;
    app.show("update-menu-check")?;
    reaches(&app, "the next check offers it again", at("available"));
    app.show("update-card-accept")?;
    reaches(&app, "a download that fails says so", at("failed"));
    check_still_shown(&app, "failed")?;
    app.show("update-menu-check")?;
    reaches(&app, "Try Again checks once more", at("available"));
    Ok(())
}

/// Check for Updates… while the installer of a cancelled update doesn't exit.
pub(super) fn held(bench: &Bench) -> Result<()> {
    allow_on_your_screen(OWNER, 120_000, "the Update card");
    let _server = bench.serve()?;
    let app = Debug::start(bench, "held", Channel::Stable, &["0.0.2", "0.0.3"])?;
    app.publish("0.0.3")?;
    let frozen = Frozen::stop(&app.app, BUNDLE_ID)?;
    app.control.call("debugCheckForUpdates", json!({}))?;
    let state = wait_state(&app.control, |s| s["phase"] == "disarming");
    check(
        "a newer version cancels the one that waits",
        state["phase"] == "disarming",
        state.to_string(),
    );
    app.show("update-menu-check")?;
    reaches(&app, "the check says that it failed", at("failed"));
    frozen.resume();
    sleep_ms(2000);
    app.show("update-menu-check")?;
    reaches(&app, "Try Again offers the newer version", at("available"));
    Ok(())
}

/// A newer version replaces the one on the open ready card.
pub(super) fn superseded(bench: &Bench) -> Result<()> {
    let (_server, app) = offered(bench, "superseded", "100000")?;
    app.show("update-card-accept")?;
    let ready = |version: &'static str| {
        move |s: &Value| {
            s["pending"] == version && s["card"]["showing"] == version && s["card"]["shown"] == true
        }
    };
    reaches(&app, "0.0.2 is on the ready card", ready("0.0.2"));
    app.publish("0.0.3")?;
    app.control.call("debugCheckForUpdates", json!({}))?;
    reaches(&app, "the card shows 0.0.3's download", at("downloading"));
    reaches(&app, "then 0.0.3 is on the ready card", ready("0.0.3"));
    Ok(())
}
