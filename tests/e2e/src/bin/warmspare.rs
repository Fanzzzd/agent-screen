//! Once the app started and the user is idle, Agent Screen makes a spare,
//! which the first display takes. Then it makes the two spares the next two
//! "+" or `create_display` of the default size take, so those add no display
//! and nothing on the Mac stops drawing. The test build counts the user as
//! idle at once (`AGENTSCREEN_IDLE_SECS=0`) and tidies every 25 s
//! (`AGENTSCREEN_TIDY_SECS`), so the tidy that refills the pool after both
//! are taken comes after the two counts, not inside the second.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e warmspare
//!
//! Makes 3 displays: one in use, and the two spares the app makes.

use std::process::ExitCode;
use std::thread;

use agent_screen_tests::{
    Control, check, create_display_default as create, e2e_log_start, e2e_log_text as log, probe,
    run_e2e_app, sleep_ms,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    run_e2e_app(
        &[
            ("AGENTSCREEN_LANG", "en"),
            ("AGENTSCREEN_IDLE_SECS", "0"),
            ("AGENTSCREEN_TIDY_SECS", "25"),
        ],
        test,
    )
}

/// Display reconfigurations while `act` runs, counted for `seconds`.
fn reconfigurations<T>(seconds: u32, act: impl FnOnce() -> Result<T>) -> Result<(T, u64)> {
    let counting = thread::spawn(move || probe(&["reconfigurations", &seconds.to_string()]));
    // The probe needs a moment to start listening.
    sleep_ms(1500);
    let value = act()?;
    let count = counting
        .join()
        .map_err(|_| anyhow::anyhow!("probe panicked"))??
        .trim()
        .parse()
        .context("count")?;
    Ok((value, count))
}

/// The log's lines since `from` about spares made, once there are `wanted`.
fn spares_made(from: usize, wanted: usize) -> Vec<String> {
    let mut made = Vec::new();
    for _ in 0..90 {
        sleep_ms(1000);
        made = log()[from..]
            .lines()
            .filter(|l| l.contains("spare made while idle"))
            .map(String::from)
            .collect();
        if made.len() >= wanted {
            break;
        }
    }
    made
}

fn test() -> Result<()> {
    let spares = spares_made(e2e_log_start(), 1);
    check(
        "an idle user gets a spare made before the first display",
        spares.len() == 1,
        format!("{spares:#?}"),
    );
    // Let it settle in place before counting.
    sleep_ms(3000);
    let control = Control::connect()?;
    let from = log().len();
    let (first, added) = reconfigurations(5, || create(&control, "first"))?;
    check(
        "the first display takes it: no display change",
        added == 0,
        format!("display {first}, {added} reconfigurations"),
    );
    // The tidies after the display was used make the spares, one each.
    let spares = spares_made(from, 2);
    check(
        "an idle user gets two spares made while displays are in use",
        spares.len() == 2,
        format!("{spares:#?}"),
    );
    // Let them settle in place before counting.
    sleep_ms(3000);
    for key in ["second", "third"] {
        let (id, added) = reconfigurations(5, || create(&control, key))?;
        check(
            &format!("the {key} display takes a spare: no display change"),
            id != first && added == 0,
            format!("display {id}, {added} reconfigurations"),
        );
    }
    Ok(())
}
