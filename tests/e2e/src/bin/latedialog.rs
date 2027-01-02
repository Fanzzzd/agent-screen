//! A page's modal dialog comes up after the agent read the page. A press on
//! a button it covers, which `WebKit` takes though no pointer could make it,
//! is refused and the reply says so and shows the dialog. Once the dialog is
//! answered, the button works.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e latedialog
//!
//! Makes one display.

use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, ToolResult, check, e2e_main, json, kill_ours, late_dialog_app, our_binary, pid_of,
    run, sh, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use regex::Regex;

fn main() -> ExitCode {
    e2e_main(|| {
        run(|| {
            let app = late_dialog_app()?;
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            let result = test(&app.to_string_lossy());
            kill_ours(our_binary("LateDialog"));
            stop_test_app();
            result
        })
    })
}

/// All the reply says: what happened, then the window's view.
fn said(reply: &ToolResult) -> String {
    let texts = reply.content.iter().filter_map(|c| c.text.as_deref());
    texts.collect::<Vec<_>>().join(
        "
",
    )
}

fn button(state: &str, label: &str) -> Option<u64> {
    Regex::new(&format!(r#"\[(\d+)\] button "{label}""#))
        .ok()?
        .captures(state)?[1]
        .parse()
        .ok()
}

fn test(app: &str) -> Result<()> {
    let client = McpClient::start(&[])?;
    let step =
        |step| -> Result<String> { Ok(said(&client.tool("operate", json!({ "steps": [step] }))?)) };
    let press = |element: u64| step(json!({ "do": "click", "element": element }));
    let mut page = said(&client.tool("operate", json!({ "app": app }))?);
    for _ in 0..10 {
        if button(&page, "Send").is_some() {
            break;
        }
        page = step(json!({ "do": "wait", "seconds": 0.5 }))?;
    }
    let send = button(&page, "Send").context(page)?;
    let sent = press(send)?;
    check("the button works", sent.contains("sent=1"), sent);

    let pid = pid_of("LateDialog").context("LateDialog isn't running")?;
    sh("/bin/kill", &["-USR1", &pid.to_string()])?;
    sleep_ms(500);
    let refused = press(send)?;
    check(
        "a press on what the dialog covers is refused",
        refused.contains("Nothing was done") && refused.contains("sent=1"),
        &refused,
    );
    let ok = button(&refused, "OK");
    check("the reply shows the dialog", ok.is_some(), &refused);

    let answered = press(ok.context("no OK button")?)?;
    let send = button(&answered, "Send").context(answered)?;
    let sent = press(send)?;
    check(
        "once it is answered, the button works again",
        sent.contains("open=0 sent=2"),
        sent,
    );

    sh("/bin/kill", &["-USR1", &pid.to_string()])?;
    sleep_ms(500);
    let covered = step(json!({ "do": "click", "name": "Send" }))?;
    check(
        "a name finds nothing that the dialog covers",
        covered.contains("nothing in the window is named") && covered.contains("sent=2"),
        covered,
    );
    let steps = json!([{ "do": "click", "name": "OK" }, { "do": "click", "name": "Send" }]);
    let both = said(&client.tool("operate", json!({ "steps": steps }))?);
    check(
        "one call answers the dialog and presses the button, both by name",
        both.contains("open=0 sent=3"),
        both,
    );
    Ok(())
}
