//! Check the Viewer's sidebar of Agent Displays without moving the user's pointer.
use agent_screen_tests::{Control, capture, check, json, run_e2e_only_app, sleep_ms, within};
use anyhow::{Context, Result};
use std::process::ExitCode;

fn main() -> ExitCode {
    run_e2e_only_app(&[], test)
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let create = |key: &str, title: &str| -> Result<u64> {
        control
            .call(
                "createDisplay",
                json!({"sessionKey":key,"title":title,"width":1600,"height":1000}),
            )
            .with_context(|| format!("make the display {title}"))?["displayId"]
            .as_u64()
            .context("display id")
    };
    let show = |surface: &str, id: u64| {
        control.call("debugShow", json!({"surface":surface,"displayId":id}))
    };
    let read = || control.call("debugViewer", json!({})).unwrap_or_default();

    let first = create("viewersidebar-a", "Fix the login page")?;
    show("viewer", first)?;
    sleep_ms(1500);
    let alone = read();
    check(
        "one display has no sidebar",
        alone["sidebar"]["displays"] == json!([]),
        alone.to_string(),
    );

    control.call("debugViewerResize", json!({"dx":-64,"dy":40}))?;
    sleep_ms(800);
    let small = read();
    check(
        "a drag shrinks the picture",
        small["image"][2].as_f64() < alone["image"][2].as_f64(),
        small.to_string(),
    );

    let second = create("viewersidebar-b", "Check the invoice")?;
    let both = |v: &serde_json::Value| {
        v["sidebar"]["displays"]
            .as_array()
            .is_some_and(|ids| ids.contains(&json!(first)) && ids.contains(&json!(second)))
    };
    let appeared = within(8, || both(&read()));
    sleep_ms(1200);
    let open = read();
    check(
        "a second display brings the sidebar and the picture keeps its size",
        appeared && open["image"][2] == small["image"][2] && open["image"][3] == small["image"][3],
        format!("{small} then {open}"),
    );
    capture(
        "viewersidebar",
        serde_json::from_value(open["frame"].clone())?,
    )?;

    control.call("debugViewerPick", json!({"displayId":second}))?;
    let switched = within(5, || read()["display"] == second);
    sleep_ms(900);
    let after = read();
    check(
        "a click on the other display switches the Viewer in place, with no Takeover",
        switched && both(&after) && after["takeover"] == false && after["frame"] == open["frame"],
        after.to_string(),
    );
    capture(
        "viewersidebar-selected",
        serde_json::from_value(after["frame"].clone())?,
    )?;

    control.call(
        "endDisplay",
        json!({"sessionKey":"viewersidebar-a","displayId":first}),
    )?;
    check(
        "closing the other display takes the sidebar away",
        within(10, || {
            let v = read();
            v["sidebar"]["displays"] == json!([]) && v["display"] == second
        }),
        read().to_string(),
    );
    show("collapse", second)?;
    Ok(())
}
