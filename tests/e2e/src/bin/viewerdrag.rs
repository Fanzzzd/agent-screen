//! The user drags a window by its title bar in the Viewer: the window moves
//! on the Agent Display, as far as the drag went, and stays there for a
//! native window, a custom-title-bar window that moves asynchronously after
//! mouseUp, a window taller than the display dragged past the Viewer image
//! edge, and a window with an attached modal sheet. Also checks Takeover
//! Viewer clicks through an empty host window into an `.appex` pop-up menu and
//! click-outside menu dismissal (#205, #207). This moves the real pointer on a local Mac.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e viewerdrag

use std::path::Path;
use std::process::ExitCode;

use agent_screen_tests::{
    Control, Window, check, e2e_eprintln, e2e_main, hid, json, kill_ours, menu_choice_app,
    our_binary, out, probe, quit_app, run, running, skip, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    e2e_main(|| {
        if running("Calculator") {
            skip("Calculator is running, and may be the user's");
        }
        run(|| {
            let fixture = menu_choice_app()?;
            let home = hid(&["where"])?;
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            let result = test(&fixture);
            std::process::Command::new("/usr/bin/pkill")
                .args(["-f", "MenuPane.appex/Contents/MacOS/MenuPane"])
                .status()
                .ok();
            kill_ours(our_binary("MenuChoice"));
            quit_app("Calculator");
            stop_test_app();
            if let [x, y] = home.split_whitespace().collect::<Vec<_>>()[..] {
                hid(&["warp", x, y])?;
            }
            result
        })
    })
}

struct Ctx<'a> {
    control: &'a Control,
    id: u64,
    w: f64,
    h: f64,
}

impl Ctx<'_> {
    fn windows_on(&self) -> Result<Vec<Window>> {
        let listed = self
            .control
            .call("listWindows", json!({ "displayId": self.id }))?;
        Ok(serde_json::from_value(listed["windows"].clone())?)
    }

    fn calculator(&self) -> Result<Option<Window>> {
        Ok(self
            .windows_on()?
            .into_iter()
            .find(|w| w.app == "Calculator"))
    }

    fn titled(&self, name: &str) -> Result<Option<Window>> {
        Ok(self
            .windows_on()?
            .into_iter()
            .find(|w| w.title == name && w.width > 0. && w.height > 0.))
    }
}

fn check_calculator_drag(ctx: &Ctx) -> Result<()> {
    let control = ctx.control;
    let w = ctx.w;
    let h = ctx.h;
    let before = ctx.calculator()?;
    check("Calculator opened on the display", before.is_some(), "");
    if let Some(before) = before {
        // Left of the toolbar's buttons: SwiftUI's background there, not the
        // window itself, is what Accessibility finds.
        let from = (
            (before.x + before.width * 0.17) / w,
            (before.y + before.height * 0.03) / h,
        );
        let by = (0.15, 0.1);
        agent_screen_tests::viewer_pointer(
            control,
            ctx.id,
            from,
            Some((from.0 + by.0, from.1 + by.1)),
        )?;
        let close = |a: &Window| {
            let moved = ((a.x - before.x) / w, (a.y - before.y) / h);
            (moved.0 - by.0).abs() < 0.02 && (moved.1 - by.1).abs() < 0.02
        };
        let mut after = None;
        for _ in 0..40 {
            sleep_ms(50);
            after = ctx.calculator()?;
            if after.as_ref().is_none_or(close) {
                break;
            }
        }
        // Check the settled frame after AppKit finishes the drag.
        sleep_ms(500);
        if after.is_some() {
            after = ctx.calculator()?;
        }
        e2e_eprintln!("viewerdrag: Calculator after the drag: {}", json!(after));
        check(
            "the window stays on the Agent Display",
            after.is_some(),
            json!(after).to_string(),
        );
        if let Some(after) = after {
            let image = control.call("debugViewer", json!({}))?["image"].clone();
            let [left, top, width, height]: agent_screen_tests::Rect =
                serde_json::from_value(image.clone())?;
            hid(&[
                "viewer",
                &ctx.id.to_string(),
                &left.to_string(),
                &top.to_string(),
                &width.to_string(),
                &height.to_string(),
                &(left + width * (after.x + before.width * 0.17) / ctx.w).to_string(),
                &(top + height * (after.y + before.height * 0.03) / ctx.h).to_string(),
                "edges",
                &after.window_id.to_string(),
            ])?;
            let moved = ((after.x - before.x) / w, (after.y - before.y) / h);
            check(
                "it moved as far as the drag went",
                (moved.0 - by.0).abs() < 0.02 && (moved.1 - by.1).abs() < 0.02,
                format!("{} -> {}, image {image}", json!(before), json!(after)),
            );
        }
    }
    Ok(())
}

fn check_tall_window_clamps(ctx: &Ctx) -> Result<()> {
    let control = ctx.control;
    let w = ctx.w;
    let h = ctx.h;
    let before_tall = ctx.titled("TallDrag")?.context("TallDrag on display")?;
    let t_from = ((before_tall.x + 110.0) / w, (before_tall.y + 20.0) / h);
    let expected_max_y = h - 1.0 - before_tall.height * 0.5;
    agent_screen_tests::viewer_pointer(control, ctx.id, t_from, Some((1.2, t_from.1 + 0.4)))?;
    sleep_ms(200);
    let mut after_tall = None;
    let mut tall_ok = false;
    for _ in 0..15 {
        after_tall = ctx.titled("TallDrag")?;
        tall_ok = after_tall.as_ref().is_some_and(|after| {
            (after.height - before_tall.height).abs() < 2.0
                && (after.x - (w - before_tall.width)).abs() < 4.0
                && (after.y - expected_max_y).abs() < 4.0
                && after.y > before_tall.y + 8.0
                && after.y + after.height * 0.5 < h
        });
        if tall_ok {
            break;
        }
        sleep_ms(50);
    }
    check(
        "a window taller than the display dragged diagonally clamps both x and center-y while keeping its height",
        tall_ok,
        format!("{} -> {}", json!(before_tall), json!(after_tall)),
    );
    Ok(())
}

fn check_sheet_window_drag(ctx: &Ctx) -> Result<()> {
    let control = ctx.control;
    let w = ctx.w;
    let h = ctx.h;
    let before_sheet = ctx.titled("SheetDrag")?.context("SheetDrag on display")?;
    let s_from = ((before_sheet.x + 110.0) / w, (before_sheet.y + 12.0) / h);
    let s_by = (-0.32, 0.10);
    agent_screen_tests::viewer_pointer(
        control,
        ctx.id,
        s_from,
        Some((s_from.0 + s_by.0, s_from.1 + s_by.1)),
    )?;
    let close = |after: &Window| {
        let moved = (
            (after.x - before_sheet.x) / w,
            (after.y - before_sheet.y) / h,
        );
        (moved.0 - s_by.0).abs() < 0.03 && (moved.1 - s_by.1).abs() < 0.03
    };
    let mut after_sheet = None;
    for _ in 0..40 {
        sleep_ms(50);
        after_sheet = ctx.titled("SheetDrag")?;
        if after_sheet.as_ref().is_none_or(close) {
            break;
        }
    }
    sleep_ms(500);
    if after_sheet.is_some() {
        after_sheet = ctx.titled("SheetDrag")?;
    }
    check(
        "a window with an attached modal sheet drags cleanly and stays on the Agent Display",
        after_sheet.as_ref().is_some_and(close),
        format!("{} -> {}", json!(before_sheet), json!(after_sheet)),
    );
    Ok(())
}

fn check_custom_drag_window(ctx: &Ctx, custom_state: &Path) -> Result<()> {
    let control = ctx.control;
    let w = ctx.w;
    let h = ctx.h;
    let before_custom = ctx.titled("CustomDrag")?.context("CustomDrag on display")?;
    let c_from = (
        (before_custom.x + 60.0) / w,
        (before_custom.y + before_custom.height - 10.0) / h,
    );
    let c_by = (0.10, 0.14);
    agent_screen_tests::viewer_pointer(control, ctx.id, c_from, None)?;
    let mut first = String::new();
    for _ in 0..40 {
        sleep_ms(50);
        first = fs_err::read_to_string(custom_state)?;
        if first == "active" {
            break;
        }
    }
    sleep_ms(300);
    agent_screen_tests::viewer_pointer(
        control,
        ctx.id,
        c_from,
        Some((c_from.0 + c_by.0, c_from.1 + c_by.1)),
    )?;
    sleep_ms(260);
    let mut after_custom = None;
    let mut custom_ok = false;
    for _ in 0..20 {
        after_custom = ctx.titled("CustomDrag")?;
        custom_ok = after_custom.as_ref().is_some_and(|after| {
            let moved = (
                (after.x - before_custom.x) / w,
                (after.y - before_custom.y) / h,
            );
            (moved.0 - c_by.0).abs() < 0.03
                && (moved.1 - c_by.1).abs() < 0.03
                && (after.width - before_custom.width).abs() < 1.0
                && (after.height - before_custom.height).abs() < 1.0
        });
        if custom_ok {
            break;
        }
        sleep_ms(60);
    }
    let reached = fs_err::read_to_string(custom_state).unwrap_or_default();
    check(
        "as on a real screen, the first click on a background window only activates it, and the next press drags its own drag view",
        first == "active" && reached.starts_with("downs=1 ") && !reached.ends_with("drags=0"),
        format!("{first} -> {reached}"),
    );
    check(
        "a custom-title-bar window yanked off the display after mouseUp returns at its dragged position, at its size",
        custom_ok,
        format!("{} -> {}", json!(before_custom), json!(after_custom)),
    );
    Ok(())
}

fn menu_bounds(id: u64) -> Result<Option<agent_screen_tests::Rect>> {
    let out = probe(&["popup", &id.to_string(), "725", "134"])?;
    if out.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&out)
        .map(Some)
        .context("invalid popup bounds")
}

fn check_appex_menu_clicks(ctx: &Ctx, pane_state: &Path) -> Result<()> {
    let control = ctx.control;
    let id = ctx.id;
    let w = ctx.w;
    let h = ctx.h;
    control.call(
        "debugTakeover",
        json!({ "sessionKey": "viewerdrag", "displayId": id, "active": true }),
    )?;
    let pop_pt = ((610.0 + 115.0) / w, (60.0 + 74.0) / h);
    agent_screen_tests::viewer_pointer(control, ctx.id, pop_pt, None)?;
    let mut state = String::new();
    for _ in 0..25 {
        state = fs_err::read_to_string(pane_state).unwrap_or_default();
        if state.contains("paneMenu=1") {
            break;
        }
        sleep_ms(50);
    }
    if state.contains("paneMenu=1")
        && let Some([mx, my, mw, mh]) = menu_bounds(id)?
    {
        agent_screen_tests::viewer_pointer(
            control,
            ctx.id,
            ((mx + mw * 0.5) / w, (my + mh * 0.82) / h),
            None,
        )?;
        for _ in 0..25 {
            state = fs_err::read_to_string(pane_state).unwrap_or_default();
            if state.contains("pane=Manually") && state.contains("paneMenu=0") {
                break;
            }
            sleep_ms(50);
        }
    }
    check(
        "Takeover Viewer click through a host window into an .appex NSMenu item picks Manually (#205, #207)",
        state.contains("pane=Manually") && state.contains("paneMenu=0"),
        state.clone(),
    );

    // AppKit calls menuWillOpen before WindowServer maps the menu.
    agent_screen_tests::viewer_pointer(control, ctx.id, pop_pt, None)?;
    for _ in 0..25 {
        state = fs_err::read_to_string(pane_state).unwrap_or_default();
        if state.contains("paneMenu=1") {
            break;
        }
        sleep_ms(50);
    }
    let menu_opened = state.contains("paneMenu=1");
    let reopened = menu_opened && menu_bounds(id)?.is_some();
    if reopened {
        agent_screen_tests::viewer_pointer(control, ctx.id, (0.92, 0.88), None)?;
        for _ in 0..25 {
            state = fs_err::read_to_string(pane_state).unwrap_or_default();
            if state.contains("paneMenu=0") {
                break;
            }
            sleep_ms(50);
        }
    }
    check(
        "Takeover Viewer click outside an open .appex NSMenu dismisses it (#207)",
        reopened && state.contains("pane=Manually") && state.contains("paneMenu=0"),
        format!("menu_opened={menu_opened} menu_mapped={reopened} state={state}"),
    );
    Ok(())
}

/// Have the fixture lay out its windows, once they rest: Agent Screen places
/// each new one as `OmniWM` lets go of it, some after `launchApp` answers.
fn lay_out(ctx: &Ctx, pane_state: &Path, custom_state: &Path) -> Result<()> {
    let mut last = Vec::new();
    let mut still = std::time::Instant::now();
    for _ in 0..200 {
        let windows = ctx.windows_on()?;
        if custom_state.exists() {
            if fs_err::read_to_string(custom_state)? == "ready" {
                e2e_eprintln!("viewerdrag: ready {windows:?}");
                return Ok(());
            }
        } else if pane_state.exists() {
            let frame = |w: &Window| (w.window_id, [w.x, w.y, w.width, w.height]);
            let frames: Vec<_> = windows.iter().map(frame).collect();
            if frames != last {
                last = frames;
                still = std::time::Instant::now();
            }
            let shown = |name: &&str| {
                let sized = |w: &Window| w.width > 0. && w.height > 0.;
                windows.iter().any(|w| w.title == **name && sized(w))
            };
            if still.elapsed().as_millis() > 1200
                && ["CustomDrag", "TallDrag", "SheetDrag"].iter().all(shown)
            {
                fs_err::write(custom_state, "layout")?;
            }
        }
        sleep_ms(50);
    }
    anyhow::bail!("drag fixtures unavailable: {:?}", ctx.windows_on()?)
}

fn test(fixture: &Path) -> Result<()> {
    let control = Control::connect()?;
    let stage_id = control.call(
        "createDisplay",
        json!({"sessionKey":"stage","title":"Adjacent","width":1728,"height":1117}),
    )?["displayId"]
        .as_u64()
        .context("adjacent display")?;
    let display = control.call(
        "createDisplay",
        json!({
            "sessionKey": "viewerdrag",
            "client": "Claude Code",
            "title": "Viewer drag",
            "width": 900,
            "height": 600,
        }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    let (w, h) = (
        display["width"].as_f64().unwrap_or(f64::NAN),
        display["height"].as_f64().unwrap_or(f64::NAN),
    );
    control.call(
        "launchApp",
        json!({ "sessionKey": "viewerdrag", "displayId": id, "app": "Calculator" }),
    )?;
    hid(&["warp", "8", "100"])?;
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(600);
    let ctx = Ctx {
        control: &control,
        id,
        w,
        h,
    };
    check_calculator_drag(&ctx)?;
    control.call(
        "debugShow",
        json!({ "surface": "collapse", "displayId": id }),
    )?;
    quit_app("Calculator");
    control
        .call(
            "debugTakeover",
            json!({ "sessionKey": "viewerdrag", "displayId": id, "active": false }),
        )
        .ok();
    sleep_ms(300);

    let pane_state = out().join("viewerdrag-pane-state");
    fs_err::remove_file(&pane_state).ok();
    let custom_state = out().join("viewerdrag-custom-state");
    fs_err::remove_file(&custom_state).ok();
    control.call(
        "launchApp",
        json!({
            "sessionKey": "viewerdrag",
            "displayId": id,
            "app": fixture,
            "environment": {
                "MENU_CUSTOM_DRAG": "1",
                "MENU_DISPLAY_ID": id.to_string(),
                "MENU_STAGE_ID": stage_id.to_string(),
                "MENU_PANE_STATE": pane_state,
                "MENU_CUSTOM_STATE": custom_state,
            }
        }),
    )?;
    lay_out(&ctx, &pane_state, &custom_state)?;

    // Quitting Calculator can raise the previous app's floating windows
    // above the Viewer. Bring up the next fixture only once it is ready.
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(600);
    check_tall_window_clamps(&ctx)?;
    check_sheet_window_drag(&ctx)?;
    check_custom_drag_window(&ctx, &custom_state)?;
    check_appex_menu_clicks(&ctx, &pane_state)?;

    control
        .call(
            "debugTakeover",
            json!({ "sessionKey": "viewerdrag", "displayId": id, "active": false }),
        )
        .ok();
    std::process::Command::new("/usr/bin/pkill")
        .args(["-f", "MenuPane.appex/Contents/MacOS/MenuPane"])
        .status()
        .ok();
    kill_ours(our_binary("MenuChoice"));
    sleep_ms(300);
    control
        .call(
            "endDisplay",
            json!({ "sessionKey": "viewerdrag", "displayId": id }),
        )
        .ok();
    Ok(())
}
