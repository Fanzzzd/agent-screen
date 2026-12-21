//! The parking mask covers at most one point at the edge and disappears on its own.

use agent_screen_tests::{
    Control, check, debug_pid, front_pid, json, probe, run_e2e_only_en, same_pt, windows_of, within,
};
use anyhow::{Context, Result};
use std::process::ExitCode;

fn main() -> ExitCode {
    run_e2e_only_en(test)
}

fn test() -> Result<()> {
    let pid = debug_pid().context("no e2e app")?;
    let control = Control::connect()?;
    let screens = probe(&["screens"])?;
    let before = windows_of(pid);
    let was_front = front_pid();
    control.call("debugShow", json!({ "surface": "parking-edge" }))?;
    let mut seen = None;
    within(1, || {
        seen = windows_of(pid).into_iter().find(|w| {
            w.layer > 0
                && w.width > 0.0
                && w.width <= 1.0
                && w.height > 1.0
                && !before.iter().any(|old| old.id == w.id)
        });
        seen.is_some()
    });
    let mask = seen.context("no new one-point edge mask appeared")?;
    let at_edge = screens.lines().any(|line| {
        let mut fields = line.split_whitespace().map(str::parse::<f64>);
        let (Some(Ok(x)), Some(Ok(y)), Some(Ok(w)), Some(Ok(h))) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return false;
        };
        (same_pt(mask.x, x) || same_pt(mask.x + mask.width, x + w))
            && mask.y >= y
            && mask.y + mask.height <= y + h
    });
    check("mask stays on a screen edge", at_edge, format!("{mask:?}"));
    let now_front = front_pid().context("cannot identify front app")?;
    check(
        "the mask does not activate Agent Screen",
        was_front == Some(now_front) || u32::try_from(now_front) != Ok(pid),
        format!("front pid {now_front}, test pid {pid}"),
    );
    check(
        "the parking mask leaves the screen after the preview",
        within(4, || {
            debug_pid() == Some(pid) && windows_of(pid).iter().all(|w| w.id != mask.id)
        }),
        format!("{mask:?}"),
    );
    Ok(())
}
