//! An Open panel goes home with its app when the agent ends its display
//! (#700). An app the user handed over opened a file panel there; the
//! app's window went back to the user at `end_display`, its panel stayed on
//! the ended display, and the app took no input, with nothing to say why.
//!
//! A stage session starts `FilePanel` on a user stand-in stage and gives it
//! up to the user. The agent session, over MCP, takes it with the user's
//! words, the app opens its panel, and the agent calls `end_display`:
//!
//! - with the panel as a sheet, both windows are back on the stage, the
//!   result lists both as returned and none for review, and the Viewer
//!   shows no ended display;
//! - with the panel on its own, it is returned too, or `failed` says the
//!   app waits on it and the Viewer shows the ended display.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e endpanel
//!
//! Makes 3 displays: the stage and one for each panel. No real pointer or
//! keyboard input, and nothing on the user's screens moves; the Viewer
//! opens there when the second panel can't leave.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, McpClient, Value, check, e2e_main, file_panel_app, json, open_user_stage, out, run,
    sh, sh_lenient, sleep_ms, start_test_app, stop_test_app, window_on_display as on, windows_of,
    within,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    e2e_main(|| {
        let tag = format!("--endpanel-{}", std::process::id());
        run(|| {
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            file_panel_app()?;
            let result = test(&tag);
            end_fixtures(&tag);
            stop_test_app();
            result
        })
    })
}

fn end_fixtures(tag: &str) {
    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "--", tag]);
    sleep_ms(500);
}

fn test(tag: &str) -> Result<()> {
    let stage = Control::connect()?;
    let stage_id = open_user_stage(&stage)?;
    let session = format!("endpanel-{}", std::process::id());
    let client = McpClient::start(&[("CLAUDE_CODE_SESSION_ID", &session)])?;

    let sheet = end_with_panel(&stage, stage_id, &client, tag, "-USR1")?;
    check(
        "a sheet goes home with its window",
        sheet.home && sheet.lists("returned") && sheet.result["state"] == "returned",
        sheet.result.to_string(),
    );
    check(
        "and the Viewer doesn't open for it",
        viewer_display(&stage) != Some(sheet.display),
        "",
    );
    end_fixtures(tag);

    let alone = end_with_panel(&stage, stage_id, &client, tag, "-USR2")?;
    check(
        "a panel on its own is never left for review unsaid",
        !alone.lists("review") && (alone.lists("returned") || alone.reason().is_some()),
        alone.result.to_string(),
    );
    if let Some(reason) = alone.reason() {
        check(
            "one that stayed says the app waits on it",
            reason.contains("is waiting on this Open or Save panel"),
            reason,
        );
        check(
            "and the Viewer opens on the ended display",
            within(3, || viewer_display(&stage) == Some(alone.display)),
            format!("{:?}", viewer_display(&stage)),
        );
    } else {
        check(
            "and it is back with its app",
            alone.home,
            alone.result.to_string(),
        );
    }

    end_fixtures(tag);
    client.close();
    stage
        .call("endDisplay", json!({ "displayId": stage_id }))
        .ok();
    Ok(())
}

/// The display the Viewer shows, if it opened.
fn viewer_display(control: &Control) -> Option<u64> {
    control.call("debugViewer", json!({})).ok()?["display"].as_u64()
}

struct Ended {
    display: u64,
    panel: u64,
    result: Value,
    /// Both the app's window and its panel are on the stage.
    home: bool,
}

impl Ended {
    /// Whether the result's `bucket` names the panel, by id or as an entry.
    fn lists(&self, bucket: &str) -> bool {
        self.result[bucket].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|w| *w == self.panel || w["window_id"] == self.panel)
        })
    }

    fn reason(&self) -> Option<&str> {
        self.result["failed"]
            .as_array()?
            .iter()
            .find(|f| f["window_id"] == self.panel)?["reason"]
            .as_str()
    }
}

/// Hand the user's `FilePanel` over, have it open its panel with `signal`,
/// and end the display.
fn end_with_panel(
    stage: &Control,
    stage_id: u64,
    client: &McpClient,
    tag: &str,
    signal: &str,
) -> Result<Ended> {
    let display = client
        .call(
            "create_display",
            json!({ "title": "End with a panel", "width": 1280, "height": 800 }),
        )?
        .display_id()
        .context("create_display gave no display_id")?;
    let app = stage.call(
        "launchApp",
        json!({
            "displayId": stage_id, "app": out().join("FilePanel.app"),
            "arguments": [format!("{tag}{signal}")],
            "environment": { "PANEL_DISPLAY": stage_id.to_string() }
        }),
    )?;
    let pid = u32::try_from(app["pid"].as_u64().context("FilePanel's pid")?)?;
    let window = app["window"]["windowId"]
        .as_u64()
        .context("FilePanel's window")?;
    sleep_ms(1500);
    stage.call(
        "debugUserWindow",
        json!({ "displayId": stage_id, "windowId": window }),
    )?;
    let placed = client.tool(
        "place_window",
        json!({
            "display_id": display, "app": "FilePanel",
            "user_instruction": "Take my FilePanel window.", "timeout_seconds": 5
        }),
    )?;
    sleep_ms(800);
    anyhow::ensure!(
        !placed.is_error && on(pid, window, display),
        "FilePanel wasn't handed over: {}",
        placed.text()
    );

    sh("/bin/kill", &[signal, &pid.to_string()])?;
    let find = || {
        windows_of(pid)
            .into_iter()
            .find(|f| f.id != window && f.width > 300.0 && on(pid, f.id, display))
    };
    let shown = within(10, || find().is_some());
    // The service draws the panel a moment after the app's empty window.
    sleep_ms(1500);
    let panel = find()
        .filter(|_| shown)
        .with_context(|| format!("no panel on the display: {:?}", windows_of(pid)))?
        .id;

    let ended = client.tool("end_display", json!({ "display_id": display }))?;
    let home = within(5, || on(pid, window, stage_id) && on(pid, panel, stage_id));
    Ok(Ended {
        display,
        panel,
        result: ended.structured_content,
        home,
    })
}
