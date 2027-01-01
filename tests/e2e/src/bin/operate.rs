//! `operate` opens an app on a display it makes itself, runs several steps in
//! one call and shows what they led to. A step that fails stops the rest and
//! the reply says which ran. The user's pointer and front app stay as they
//! are.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e operate
//!
//! Makes 1 display. Skips while Calculator runs, since it may be yours;
//! quits Calculator after.

use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, ToolResult, check, cursor, e2e_main, front_pid, json, quit_app, run, running, skip,
    start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use regex::Regex;

fn main() -> ExitCode {
    e2e_main(|| {
        if running("Calculator") {
            skip("Calculator is running and may be yours");
        }
        run(|| {
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            let result = test();
            quit_app("Calculator");
            stop_test_app();
            result
        })
    })
}

fn button(state: &ToolResult, label: &str) -> Result<u64> {
    Regex::new(&format!(r#"\[(\d+)\] button "{label}""#))?
        .captures(state.first_text())
        .with_context(|| format!("no button {label}: {}", state.first_text()))?[1]
        .parse()
        .context("element number")
}

fn test() -> Result<()> {
    let client = McpClient::start(&[])?;
    let (pointer, front) = (cursor(), front_pid());
    let opened = client.tool("operate", json!({ "app": "Calculator" }))?;
    check(
        "one call opens the app and shows its window",
        !opened.is_error && opened.image().is_some(),
        opened.first_text().lines().next().unwrap_or_default(),
    );
    let (seven, add) = (button(&opened, "7")?, button(&opened, "Add")?);
    let equals = button(&opened, "Equals")?;
    let click = |element: u64| json!({ "do": "click", "element": element });

    let added = client.tool(
        "operate",
        json!({ "steps": [click(seven), click(add), { "do": "key", "text": "8" }, click(equals)] }),
    )?;
    check(
        "four steps run in one call",
        !added.is_error && added.first_text().contains("15"),
        added.first_text(),
    );

    let named = client.tool(
        "operate",
        json!({ "steps": [
            { "do": "click", "name": "All Clear" },
            { "do": "click", "name": "9" },
            { "do": "click", "name": "Add" },
            { "do": "click", "name": "4" },
            { "do": "click", "name": "Equals" },
        ] }),
    )?;
    check(
        "steps find buttons by their names",
        !named.is_error && named.first_text().contains("13"),
        named.first_text(),
    );

    let failed = client.tool(
        "operate",
        json!({ "steps": [click(seven), click(9999), click(seven)] }),
    )?;
    check(
        "a step that fails stops the rest and names what ran",
        failed
            .first_text()
            .starts_with("Step 1 ran; don't repeat it. Step 2 (click) failed"),
        failed.first_text().lines().next().unwrap_or_default(),
    );

    let now = cursor();
    check(
        "the pointer stayed where it was",
        (now.x - pointer.x).abs() < 1.0 && (now.y - pointer.y).abs() < 1.0,
        format!("{pointer:?} -> {now:?}"),
    );
    check(
        "the front app stayed in front",
        front_pid() == front,
        format!("{front:?} -> {:?}", front_pid()),
    );
    Ok(())
}
