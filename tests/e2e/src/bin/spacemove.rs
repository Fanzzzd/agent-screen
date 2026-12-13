//! Moving an agent's window between macOS Spaces without switching one.
//! A Space switch while the displays share one Space, or a display change,
//! can leave a window on a Space its Agent Display doesn't show; Agent
//! Screen moves it back through SkyLight's bridged Space move, the only
//! one macOS 14.5 and later honor for another app's window. Here a
//! Calculator window on display A goes to display B's Space and back
//! through the same call, and a Space change pass (`debugSpaceChanged`)
//! leaves it on B's Space, which a display shows. No display that was
//! there before shows another Space.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e spacemove
//!
//! Makes 2 displays, one per session. Skips while Calculator runs, since
//! it may be yours; quits Calculator after.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, McpClient, Value, check, e2e_eprintln, instance, json, quit_app, run, running, skip,
    sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result, bail};

/// Each display's identifier and the Space it shows.
fn displays(control: &Control) -> Result<Vec<(String, u64)>> {
    let reply = control.call("debugSpaces", json!({}))?;
    Ok(reply["displays"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|d| Some((d["uuid"].as_str()?.to_string(), d["current"].as_u64()?)))
        .collect())
}

fn spaces_of(control: &Control, window: u64) -> Vec<u64> {
    control
        .call("debugWindowSpaces", json!({ "windowId": window }))
        .ok()
        .and_then(|r| r["spaces"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_u64)
        .collect()
}

/// Whether `window` is on `space` alone within 2 s: the move is
/// asynchronous.
fn lands(control: &Control, window: u64, space: u64) -> bool {
    for _ in 0..40 {
        sleep_ms(50);
        if spaces_of(control, window) == [space] {
            return true;
        }
    }
    false
}

fn main() -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    if running("Calculator") {
        skip("Calculator is running and may be yours");
    }
    run(|| {
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let control = Control::connect()?;
        let before = displays(&control)?;
        let a = McpClient::start(&[("CLAUDE_CODE_SESSION_ID", "spacemove-a")])?;
        let b = McpClient::start(&[("CLAUDE_CODE_SESSION_ID", "spacemove-b")])?;
        let mut made = Vec::new();
        let result = test(&control, &a, &b, &before, &mut made);
        quit_app("Calculator");
        sleep_ms(500);
        for (client, id) in made.iter().rev() {
            let client = if *client == 0 { &a } else { &b };
            client.call("end_display", json!({ "display_id": id })).ok();
            sleep_ms(1000);
        }
        // Ended displays stay as spares until the app quits; the user's
        // displays show the Spaces they showed.
        check(
            "no display that was there shows another Space",
            unchanged(&control, &before).is_ok(),
            format!("{:?}", displays(&control)),
        );
        stop_test_app();
        result
    })
}

/// No display that was there before shows another Space.
fn unchanged(control: &Control, before: &[(String, u64)]) -> Result<()> {
    let now = displays(control)?;
    for shown in before {
        if !now.contains(shown) {
            bail!(
                "display {} no longer shows Space {}: {now:?}",
                shown.0,
                shown.1
            );
        }
    }
    Ok(())
}

/// A new display for `client`, and the Space it shows.
fn new_display(
    control: &Control,
    client: &McpClient,
    which: usize,
    made: &mut Vec<(usize, u64)>,
) -> Result<(u64, u64)> {
    let known = displays(control)?;
    let generation = control.call("debugRegather", json!({}))?["generation"]
        .as_u64()
        .unwrap_or(0);
    let reply = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = reply.display_id().context("display id")?;
    made.push((which, id));
    // The display change's regather puts back windows that fell off their
    // display, Space and all: wait it out.
    for _ in 0..200 {
        sleep_ms(100);
        let regather = control.call("debugRegather", json!({}))?;
        if regather["generation"].as_u64().unwrap_or(0) > generation
            && regather["running"] == json!(false)
        {
            break;
        }
    }
    let space = displays(control)?
        .into_iter()
        .find(|d| !known.iter().any(|k| k.0 == d.0))
        .map(|(_, space)| space);
    space
        .map(|space| (id, space))
        .with_context(|| format!("display {id} isn't in the Spaces list"))
}

fn test(
    control: &Control,
    a: &McpClient,
    b: &McpClient,
    before: &[(String, u64)],
    made: &mut Vec<(usize, u64)>,
) -> Result<()> {
    let (display, space_a) = new_display(control, a, 0, made)?;
    a.call(
        "launch_app",
        json!({ "display_id": display, "app": "Calculator" }),
    )?;
    sleep_ms(1500);
    let window = a
        .call("list_windows", json!({ "display_id": display }))?
        .windows()
        .unwrap_or_default()
        .into_iter()
        .find(|w| w.app == "Calculator")
        .context("no Calculator window on the display")?
        .window_id;
    check(
        "Calculator opens on its display's Space",
        spaces_of(control, window) == [space_a],
        format!("on {:?}, display on {space_a}", spaces_of(control, window)),
    );
    let (_, space_b) = new_display(control, b, 1, made)?;
    unchanged(control, before)?;

    let moved = control.call(
        "debugMoveToSpace",
        json!({ "windowId": window, "space": space_b }),
    )?;
    check(
        "the bridged move puts another app's window on another Space",
        moved["moved"] == json!(true) && lands(control, window, space_b),
        format!("{moved}, on {:?}", spaces_of(control, window)),
    );
    unchanged(control, before)?;

    // On a Space a display shows: a Space change pass leaves it there.
    control.call("debugSpaceChanged", json!({}))?;
    sleep_ms(1500);
    check(
        "a window on a Space a display shows stays there",
        spaces_of(control, window) == [space_b],
        format!("on {:?}", spaces_of(control, window)),
    );

    let back = control.call(
        "debugMoveToSpace",
        json!({ "windowId": window, "space": space_a }),
    )?;
    check(
        "it moves back to its display's Space",
        back["moved"] == json!(true) && lands(control, window, space_a),
        format!("{back}, on {:?}", spaces_of(control, window)),
    );
    unchanged(control, before)?;

    let listed = a
        .call("list_windows", json!({ "display_id": display }))?
        .windows()
        .unwrap_or_default()
        .iter()
        .any(|w| w.window_id == window);
    check("list_windows still lists it", listed, "");
    let state = a.tool(
        "get_window_state",
        json!({ "display_id": display, "window_id": window, "image": false }),
    );
    check(
        "get_window_state still reads it",
        state.as_ref().is_ok_and(|r| !r.first_text().is_empty()),
        format!("{:?}", state.as_ref().err()),
    );
    Ok(())
}
