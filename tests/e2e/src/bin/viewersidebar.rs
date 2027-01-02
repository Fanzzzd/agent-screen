//! Check the Viewer's sidebar of Agent Displays without moving the user's pointer.
use agent_screen_tests::{Control, capture, check, json, run_e2e_only_app, sleep_ms, within};
use anyhow::{Context, Result};
use serde_json::Value;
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
    let both = |v: &Value| {
        v["sidebar"]["displays"]
            .as_array()
            .is_some_and(|ids| ids.contains(&json!(first)) && ids.contains(&json!(second)))
    };
    // The e2e instance keeps the fold an interrupted run left.
    if within(8, || read()["sidebar"]["switches"] == true) && read()["sidebar"]["folded"] == true {
        control.call("debugViewerPick", json!({"control":"sidebar"}))?;
    }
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

    fold(&control, &after)?;
    close_tiles(&control, second)?;

    control.call(
        "endDisplay",
        json!({"sessionKey":"viewersidebar-a","displayId":first}),
    )?;
    check(
        "closing the other display takes the sidebar away",
        within(10, || {
            let v = read();
            v["sidebar"]["switches"] == false && v["display"] == second
        }),
        read().to_string(),
    );
    show("collapse", second)?;
    Ok(())
}

/// Fold the sidebar away and bring it back.
fn fold(control: &Control, before: &Value) -> Result<()> {
    let read = || control.call("debugViewer", json!({})).unwrap_or_default();
    let toggle = || control.call("debugViewerPick", json!({"control":"sidebar"}));
    let width = |v: &Value| v["image"][2].as_f64().unwrap_or_default();
    toggle()?;
    let folded = within(5, || listed(&read()).is_empty());
    sleep_ms(800);
    let big = read();
    check(
        "folding the sidebar grows the picture and puts Close in the header",
        folded && width(&big) > width(before) && big["close"].is_array(),
        format!("{before} then {big}"),
    );
    capture(
        "viewersidebar-folded",
        serde_json::from_value(big["frame"].clone())?,
    )?;
    toggle()?;
    let back = within(5, || listed(&read()).len() == 2);
    sleep_ms(800);
    let unfolded = read();
    check(
        "unfolding it puts the Viewer back as it was",
        back && unfolded["frame"] == before["frame"] && unfolded["close"].is_null(),
        format!("{before} then {unfolded}"),
    );
    Ok(())
}

/// Close, from their tiles, two displays no agent uses, which go without
/// asking: the one in the picture, then one the picture does not show.
fn close_tiles(control: &Control, shown: u64) -> Result<()> {
    let read = || control.call("debugViewer", json!({})).unwrap_or_default();
    let show = |id: u64| {
        control.call("debugShow", json!({"surface":"viewer","displayId":id}))?;
        within(5, || read()["display"] == id);
        sleep_ms(900);
        anyhow::Ok(())
    };
    let close = |id: u64| {
        control.call(
            "debugViewerPick",
            json!({"control":"tileClose","displayId":id}),
        )
    };
    let before = listed(&read());
    let mut made = Vec::new();
    for count in 1..=2 {
        control.call("debugShow", json!({"surface":"create"}))?;
        within(15, || listed(&read()).len() == before.len() + count);
        made = listed(&read()).split_off(before.len());
    }
    let [third, fourth] = made[..] else {
        anyhow::bail!("Peek made {made:?}, not two displays");
    };
    show(third)?;
    close(third)?;
    check(
        "closing the display in the picture moves the Viewer to the one beside it",
        within(15, || {
            let v = read();
            !listed(&v).contains(&third) && v["display"] == fourth
        }),
        read().to_string(),
    );
    show(shown)?;
    close(fourth)?;
    check(
        "a tile's Close ends that display and leaves the picture alone",
        within(15, || {
            let v = read();
            listed(&v) == before && v["display"] == shown
        }),
        read().to_string(),
    );
    Ok(())
}

fn listed(viewer: &Value) -> Vec<u64> {
    viewer["sidebar"]["displays"]
        .as_array()
        .map(|ids| ids.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default()
}
