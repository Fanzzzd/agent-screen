//! `operate` opens an app on a display it makes itself, runs several steps in
//! one call and shows what they led to. A step that fails stops the rest and
//! the reply says which ran. Steps in an earlier window that another app's
//! window covers all run, as that window comes to the front of the display; a
//! click is refused while it can't. Each of two windows that cover each other
//! comes forward right after a click in the other. An app this Mac doesn't have gets the
//! names of those that run. It goes on in a window another tool moved to
//! another display of the session, by app and by number. The user's pointer
//! and front app stay as they are.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e operate
//!
//! Makes 2 displays. Skips while Calculator runs, since it may be yours;
//! quits Calculator after.

use std::process::ExitCode;

use agent_screen_model::model::Rect;
use agent_screen_tests::{
    McpClient, ToolResult, check, cursor, e2e_main, front_pid, hover_app, json, kill_ours,
    our_binary, quit_app, run, running, sh_lenient, skip, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use regex::Regex;

fn main() -> ExitCode {
    e2e_main(|| {
        if running("Calculator") {
            skip("Calculator is running and may be yours");
        }
        run(|| {
            let other = hover_app()?;
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            let result = test(&other.to_string_lossy());
            quit_app("Calculator");
            kill_ours(our_binary("Hover"));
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

/// Where the button is, in display pixels.
fn place(state: &ToolResult, label: &str) -> Result<[f64; 2]> {
    let found = Regex::new(&format!(r#"button "{label}".* at \((\d+),(\d+)\)"#))?;
    let at = found
        .captures(state.first_text())
        .with_context(|| format!("no place for {label}: {}", state.first_text()))?;
    Ok([at[1].parse()?, at[2].parse()?])
}

/// The window's frame, in display pixels.
fn frame(state: &ToolResult) -> Result<Rect> {
    let found = Regex::new(r"(?m)^\[0\] window.* at \((\d+),(\d+)\) (\d+)×(\d+)")?;
    let at = found
        .captures(state.first_text())
        .with_context(|| format!("no frame: {}", state.first_text()))?;
    let [x, y, width, height] = [1, 2, 3, 4].map(|i| at[i].parse::<f64>().unwrap_or_default());
    Ok(Rect::new(x - width / 2.0, y - height / 2.0, width, height))
}

fn window(state: &ToolResult) -> Result<u64> {
    Regex::new(r"(?m)^Window (\d+)")?
        .captures(state.first_text())
        .with_context(|| format!("no window: {}", state.first_text()))?[1]
        .parse()
        .context("window number")
}

fn test(other: &str) -> Result<()> {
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

    let unknown = client.tool("operate", json!({ "app": "No Such App" }))?;
    check(
        "an app this Mac doesn't have gets the names of those that run",
        unknown.is_error
            && unknown
                .first_text()
                .split_once("Running now:")
                .is_some_and(|(_, names)| names.contains("Calculator")),
        unknown.first_text(),
    );

    let calculator = window(&opened)?;
    let second_view = client.tool("operate", json!({ "app": other }))?;
    check(
        "a second app opens beside the first",
        window(&second_view).is_ok_and(|id| id != calculator),
        second_view.first_text().lines().next().unwrap_or_default(),
    );
    let four = place(&opened, "4")?;
    check(
        "the second app's window covers a button of the first",
        frame(&second_view)?.contains(four.into()),
        format!("{four:?}"),
    );
    // A stopped app can't bring its window forward.
    let signal = |name: &str| sh_lenient("/usr/bin/pkill", &[name, "-x", "Calculator"]);
    let _ = signal("-STOP");
    let refused = client.tool(
        "operate",
        json!({ "window": calculator, "steps": [{ "do": "click", "at": four }] }),
    );
    let _ = signal("-CONT");
    let refused = refused?;
    check(
        "a click never goes to the window that still covers its point",
        refused.first_text().contains("covers that point of window"),
        refused.first_text(),
    );
    let result = Regex::new(r#"value="[^"\d]*592""#)?;
    let back = client.tool(
        "operate",
        json!({ "window": calculator, "steps": [
            { "do": "click", "at": four },
            { "do": "click", "name": "Multiply" },
            { "do": "key", "text": "8" },
            { "do": "click", "name": "Equals" },
        ] }),
    )?;
    check(
        "steps back in the first window, covered by the other, all run",
        !back.is_error
            && window(&back).is_ok_and(|id| id == calculator)
            && result.is_match(back.first_text())
            && !back.first_text().contains("Stopped there"),
        back.first_text(),
    );

    let hover = window(&second_view)?;
    takes_turns_in_front(&client, calculator, hover, four)?;
    on_any_display(&client, calculator, other, hover)?;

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

/// Both windows hold `at`, and the one clicked last covers the other there:
/// macOS drops a plain raise of the other, as its app was clicked earlier.
fn takes_turns_in_front(
    client: &McpClient,
    calculator: u64,
    hover: u64,
    at: [f64; 2],
) -> Result<()> {
    for (named, id) in [
        ("the second app's", hover),
        ("the first app's", calculator),
        ("the second app's, again,", hover),
    ] {
        let clicked = client.tool(
            "operate",
            json!({ "window": id, "steps": [{ "do": "click", "at": at }] }),
        )?;
        check(
            &format!("{named} window comes forward after a click in the other"),
            !clicked.is_error
                && window(&clicked).is_ok_and(|shown| shown == id)
                && !clicked.first_text().contains("failed"),
            clicked.first_text(),
        );
    }
    Ok(())
}

/// `calculator` moves to a second display through other tools; `hover`, the
/// window of `other`, stays on the first.
fn on_any_display(client: &McpClient, calculator: u64, other: &str, hover: u64) -> Result<()> {
    let made = client.tool("create_display", json!({ "new": true }))?;
    let display = &made.structured_content["display_id"];
    let moved = client.tool(
        "place_window",
        json!({ "display_id": display, "app": "Calculator" }),
    )?;
    check(
        "another tool moves the window to a second display",
        !moved.is_error && display.is_u64(),
        format!("{} {}", made.structured_content, moved.first_text()),
    );
    let (first, second) = (json!("Calculator"), json!(other));
    for (named, app, id) in [
        ("the app there", first, calculator),
        ("the app on the earlier display", second, hover),
    ] {
        let by_app = client.tool("operate", json!({ "app": app }))?;
        check(
            &format!("naming {named} goes on in its window"),
            window(&by_app).is_ok_and(|found| found == id),
            by_app.first_text(),
        );
    }
    let none = client.tool("operate", json!({ "window": 999_999 }))?;
    check(
        "a number no window has is refused, not taken for the one in front",
        none.is_error
            && none
                .first_text()
                .contains("is not on a display of this session"),
        none.first_text(),
    );
    let by_number = client.tool(
        "operate",
        json!({ "window": calculator, "steps": [
            { "do": "key", "text": "Escape" },
            { "do": "click", "name": "9" },
        ] }),
    )?;
    check(
        "a window's number is enough on any display",
        window(&by_number).is_ok_and(|id| id == calculator)
            && !by_number.first_text().contains("failed"),
        by_number.first_text(),
    );
    Ok(())
}
