//! The Displays window, through `debugShow` and `debugDisplaysState`. With
//! one e2e display up, the snapshot draws no tile for an Agent Display
//! or AeroSpace's closet, counts the hidden ones, and
//! classes the e2e display as this instance's. Each `displays-*` surface
//! renders in English and Chinese with its made-up diagnosis, its buttons
//! and its lines, and is captured under target/e2e. The real Universal
//! Control config decodes, or that check says why it doesn't. In
//! `displays-multi` the arrangement editor drags a screen, snaps it flush
//! and aligned, sets another main display, resets, fails an Apply as macOS
//! would and applies the made-up screens, each step captured; a lone
//! screen can't be dragged. Read-only for the real Mac: no button is
//! pressed, no real arrangement is applied, System Settings is never
//! opened, no pointer or keyboard. The window shows on your screen for a
//! few seconds.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e displayspanel
//!
//! Makes 1 display, once, in the English pass. `--previews-only` skips
//! the real display creation and checks the window without reconfiguring macOS.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Frame, Value, check, debug_pid, e2e_println, json, out, run_e2e, same_pt, sh,
    sleep_ms, start_test_app, stop_test_app, windows_of,
};
use anyhow::{Context, Result};

/// Each surface: what its first diagnosis line says, in English, and the
/// buttons it shows.
const SURFACES: &[(&str, &str, &[&str])] = &[
    (
        "displays-ok",
        "uc: peer#1 linked to user display (main)",
        &["displays-open"],
    ),
    (
        "displays-multi",
        "uc: peer#1 linked to user display, right edge",
        &["displays-open"],
    ),
    (
        "displays-closet-link",
        "uc: peer#1 linked to closet display, right edge",
        &["displays-how", "displays-open"],
    ),
    (
        "displays-agent-link",
        "uc: peer#1 linked to ours display, right edge",
        &["displays-how", "displays-open"],
    ),
    (
        "displays-offline-link",
        "uc: peer#1 link endpoint not online",
        &["displays-how", "displays-open"],
    ),
    (
        "displays-edge-held",
        "uc: no stored link; right edge held by ours display",
        &["displays-park", "displays-how", "displays-open"],
    ),
    ("displays-mirror", "uc: no stored link", &["displays-open"]),
    (
        "displays-fix",
        "uc: peer#1 linked to closet display, right edge",
        &["displays-fix-open", "displays-fix-done"],
    ),
];

fn main() -> ExitCode {
    let previews_only = std::env::args().any(|arg| arg == "--previews-only");
    run_e2e(|| {
        let mut result = Ok(());
        for lang in ["en", "zh-Hans"] {
            stop_test_app();
            start_test_app(&[
                ("AGENTSCREEN_LANG", lang),
                ("AGENTSCREEN_LOCAL_DESKTOP_PREVIEW", "0"),
            ])?;
            let pid = debug_pid().context("no test app")?;
            let control = Control::connect()?;
            if lang == "en" && !previews_only {
                let snap = snapshot(&control);
                result = result.and(snap);
            }
            agent_screen_tests::countdown();
            let surf = surfaces(&control, pid, lang);
            result = result.and(surf);
            control
                .call("debugShow", json!({ "surface": "displays-close" }))
                .ok();
            drop(control);
        }
        stop_test_app();
        result
    })
}

fn state(control: &Control) -> Result<Value> {
    control.call("debugDisplaysState", json!({}))
}

/// The real snapshot with one e2e display up: nothing hidden is drawn.
fn snapshot(control: &Control) -> Result<()> {
    let id = control.call(
        "createDisplay",
        json!({ "sessionKey": "panel", "title": "panel", "width": 1280, "height": 800 }),
    )?["displayId"]
        .as_u64()
        .context("display id")?;
    sleep_ms(800);
    let s = state(control)?;
    let tiles = s["tiles"].as_array().cloned().unwrap_or_default();
    let visible = tiles
        .iter()
        .all(|t| match (t["vendor"].as_u64(), t["model"].as_u64()) {
            (Some(0x5353), Some(0 | 1)) | (Some(0x4145), Some(1)) => false,
            (Some(_), Some(_)) => true,
            _ => false,
        });
    check(
        "the window is closed, so the state is a fresh read",
        s["window"]["open"] == false,
        s["window"].to_string(),
    );
    check(
        "at least one tile and no hidden display",
        !tiles.is_empty() && visible,
        format!("tiles {tiles:?}"),
    );
    check(
        "the e2e display is no tile",
        tiles.iter().all(|t| t["id"].as_u64() != Some(id)),
        format!("display {id}"),
    );
    let class = s["classes"]
        .as_array()
        .and_then(|c| c.iter().find(|d| d["id"].as_u64() == Some(id)))
        .map(|d| d["class"].clone());
    check(
        "the e2e display is classed as this instance's",
        class == Some(json!("ours")),
        format!("{class:?}"),
    );
    let hidden = s["hidden"].as_u64().unwrap_or(0);
    let counted = ["ours", "other-instance", "closet"]
        .iter()
        .map(|c| s["counts"][c].as_u64().unwrap_or(0))
        .sum::<u64>();
    check(
        "the hidden count covers every Agent Display and the closet",
        hidden >= 1 && hidden == counted,
        format!("hidden {hidden}, counts {}", s["counts"]),
    );
    let diagnosis: Vec<String> = s["diagnosis"]
        .as_array()
        .map(|d| {
            d.iter()
                .filter_map(|l| l.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    for line in &diagnosis {
        e2e_println!("  {line}");
    }
    let unreadable = diagnosis.iter().find(|l| l.contains("unreadable"));
    match unreadable {
        Some(line) => e2e_println!("SKIP the real config decodes: {line}"),
        None => {
            check(
                "the real config decodes",
                diagnosis.iter().any(|l| l.starts_with("uc: ")),
                diagnosis.join("; "),
            );
        }
    }
    control.call(
        "endDisplay",
        json!({ "sessionKey": "panel", "displayId": id }),
    )?;
    Ok(())
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

fn window(pid: u32) -> Option<Frame> {
    windows_of(pid)
        .into_iter()
        .find(|w| same_pt(w.width, 640.0) && w.layer == 0)
}

fn surfaces(control: &Control, pid: u32, lang: &str) -> Result<()> {
    // The real displays first: the window opens and reads.
    control.call("debugShow", json!({ "surface": "displays" }))?;
    sleep_ms(1200);
    let s = state(control)?;
    let real_ok = check(
        &format!("{lang}: debugShow reads real display geometry without desktop images"),
        s["window"]["open"] == true
            && s["window"]["preview"].is_null()
            && s["window"]["source"] == "metadata"
            && s["window"]["desktopPreviews"] == 0
            && s["window"]["reads"].as_u64().unwrap_or(0) >= 1
            && window(pid).is_some(),
        s["window"].to_string(),
    );
    if real_ok {
        capture(control, pid, &format!("displayspanel-real-{lang}"))?;
    }
    for (surface, first, buttons) in SURFACES {
        control.call("debugShow", json!({ "surface": surface }))?;
        sleep_ms(500);
        let s = state(control)?;
        let w = &s["window"];
        let lines: Vec<String> = w["lines"]
            .as_array()
            .map(|l| {
                l.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let shown: Vec<&str> = w["buttons"]
            .as_array()
            .map(|b| b.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let preview_ok = check(
            &format!("{lang}: {surface} shows its made-up diagnosis"),
            w["preview"] == *surface
                && w["source"] == "example"
                && w["desktopPreviews"] == 0
                && s["diagnosis"][0] == *first,
            format!("{} {}", w["preview"], s["diagnosis"]),
        );
        check(
            &format!("{lang}: {surface} shows its buttons"),
            shown == *buttons,
            format!("{shown:?}"),
        );
        let language = if lang == "en" {
            lines.iter().all(|l| !has_cjk(l))
        } else {
            lines.iter().filter(|l| has_cjk(l)).count() >= 2
        };
        check(
            &format!("{lang}: {surface} renders its lines in the language"),
            lines.len() >= 2 && language,
            lines.join(" | "),
        );
        if *surface == "displays-fix" {
            check(
                &format!("{lang}: displays-fix opens How to Fix"),
                w["fix"] == true,
                w.to_string(),
            );
        }
        if *surface == "displays-mirror" {
            let tiles = s["tiles"].as_array().cloned().unwrap_or_default();
            check(
                &format!("{lang}: a mirror set is one tile"),
                tiles.len() == 2 && tiles.iter().any(|t| t["members"] == 2),
                s["tiles"].to_string(),
            );
        }
        if preview_ok {
            capture(control, pid, &format!("displayspanel-{surface}-{lang}"))?;
        }
        if *surface == "displays-closet-link" {
            lone(control, lang)?;
        }
        if *surface == "displays-multi" {
            check(
                &format!("{lang}: displays-multi parks Auto on the left, away from the peer"),
                w["park"]["mode"] == "auto"
                    && w["park"]["side"] == "left"
                    && w["park"]["recommended"] == "left",
                w["park"].to_string(),
            );
            arrange(control, pid, lang)?;
        }
    }
    control.call("debugShow", json!({ "surface": "displays-close" }))?;
    sleep_ms(500);
    let s = state(control)?;
    check(
        &format!("{lang}: displays-close closes the window"),
        s["window"]["open"] == false && window(pid).is_none(),
        s["window"].to_string(),
    );
    Ok(())
}

fn arrange_call(control: &Control, args: Value) -> Result<Value> {
    control.call("debugDisplaysArrange", args)
}

fn arrange_state(control: &Control) -> Result<Value> {
    Ok(state(control)?["window"]["arrange"].clone())
}

fn tile(a: &Value, id: u64) -> Vec<f64> {
    a["tiles"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["id"].as_u64() == Some(id)))
        .and_then(|t| t["bounds"].as_array())
        .map(|b| b.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_default()
}

/// A single screen: nothing to drag, and the window says one is connected.
fn lone(control: &Control, lang: &str) -> Result<()> {
    let a = arrange_state(control)?;
    let refused = arrange_call(
        control,
        json!({ "action": "drag", "id": 1, "x": 100, "y": 100 }),
    );
    check(
        &format!("{lang}: a lone screen can't be dragged"),
        a["arrangeable"] == false && refused.is_err(),
        format!("{a} {refused:?}"),
    );
    let lines = state(control)?["window"]["lines"].to_string();
    let one = if lang == "en" {
        "1 display connected"
    } else {
        "已连接 1 块显示器"
    };
    check(
        &format!("{lang}: the window says one display is connected"),
        lines.contains(one),
        lines,
    );
    let side = state(control)?["window"]["park"]["side"].clone();
    let other = if side == "left" { "right" } else { "left" };
    arrange_call(control, json!({ "action": format!("park-{other}") }))?;
    let after = state(control)?["window"].clone();
    check(
        &format!("{lang}: dragging the parking marker switches sides on a single screen"),
        after["park"]["side"] == other
            && after["park"]["mode"] == "manual"
            && after["arrange"]["changed"] == false,
        after.to_string(),
    );
    Ok(())
}

fn place(control: &Control, pid: u32, lang: &str) -> Result<()> {
    arrange_call(control, json!({ "action": "select", "id": 3 }))?;
    let before = arrange_state(control)?;
    let unknown = arrange_call(
        control,
        json!({ "action": "drag", "id": 9999, "x": 0, "y": 0 }),
    );
    check(
        &format!("{lang}: dragging a missing screen preserves the selected screen and its targets"),
        unknown.is_err() && arrange_state(control)? == before,
        format!("{unknown:?}"),
    );
    sleep_ms(250);
    capture(control, pid, &format!("displayspanel-targets-{lang}"))?;
    let picture = |id: &str| fs_err::read(out().join(format!("displayspanel-{id}-{lang}.png")));
    check(
        &format!("{lang}: selecting a display redraws the map"),
        picture("targets")? != picture("displays-multi")?,
        "the two window captures must differ",
    );
    let rejected = arrange_call(control, json!({ "action": "place", "x": 0, "y": 0 }));
    arrange_call(control, json!({ "action": "place", "x": 864, "y": 1657 }))?;
    let after = arrange_state(control)?;
    check(
        &format!("{lang}: a free position stages the centered display without applying"),
        before["changed"] == false
            && rejected.is_err()
            && after["valid"] == true
            && tile(&after, 3) == vec![-96., 1117., 1920., 1080.]
            && before["applies"] == after["applies"],
        after.to_string(),
    );
    arrange_call(control, json!({ "action": "reset" }))?;
    Ok(())
}

fn drag_below(control: &Control, pid: u32, lang: &str) -> Result<()> {
    let a = arrange_state(control)?;
    arrange_call(
        control,
        json!({ "action": "drag", "id": 3, "x": 0, "y": 1117, "hold": true }),
    )?;
    let interrupted = arrange_call(control, json!({ "action": "park-right" }));
    arrange_call(control, json!({ "action": "reset" }))?;
    check(
        &format!("{lang}: another gesture cannot steal a drag and Reset clears it"),
        interrupted.is_err() && arrange_state(control)? == a,
        format!("{interrupted:?}"),
    );
    let moving = arrange_call(
        control,
        json!({ "action": "drag", "id": 3, "x": 1300, "y": 300, "hold": true }),
    )?;
    // Held: the dashed outline shows where the DELL started.
    let held = arrange_call(
        control,
        json!({ "action": "drag", "id": 3, "x": 10, "y": 1130, "hold": true }),
    )?;
    sleep_ms(300);
    capture(control, pid, &format!("displayspanel-drag-{lang}"))?;
    arrange_call(control, json!({ "action": "drop" }))?;
    check(
        &format!("{lang}: dropped below the built-in, it snaps flush, left edges aligned"),
        moving["snapped"] == json!([1728.0, 300.0, 1920.0, 1080.0])
            && held["snapped"] == json!([0.0, 1117.0, 1920.0, 1080.0]),
        held.to_string(),
    );
    Ok(())
}

/// The editor on the made-up three screens: built-in 1728x1117 at 0,0
/// (main), Studio Display 2560x1440 left of it, DELL 1920x1080 right of it.
fn arrange(control: &Control, pid: u32, lang: &str) -> Result<()> {
    let a = arrange_state(control)?;
    check(
        &format!("{lang}: three screens to arrange, nothing changed yet"),
        a["arrangeable"] == true
            && a["changed"] == false
            && a["tiles"].as_array().map(Vec::len) == Some(3),
        a.to_string(),
    );
    place(control, pid, lang)?;
    drag_below(control, pid, lang)?;
    let a = arrange_state(control)?;
    let buttons = state(control)?["window"]["arrangeButtons"].clone();
    check(
        &format!("{lang}: a changed draft offers Set as Main, Reset and Apply"),
        a["changed"] == true
            && a["valid"] == true
            && buttons == json!(["displays-main", "displays-reset", "displays-apply"]),
        format!("{a} {buttons}"),
    );
    // Into the built-in: pushed out to the nearest edge, never overlapping.
    let pushed = arrange_call(
        control,
        json!({ "action": "drag", "id": 3, "x": 1000, "y": 300 }),
    )?;
    check(
        &format!("{lang}: dropped onto the built-in, it is pushed flush off it"),
        pushed["snapped"] == json!([1728.0, 300.0, 1920.0, 1080.0]),
        pushed.to_string(),
    );
    arrange_call(
        control,
        json!({ "action": "drag", "id": 3, "x": 10, "y": 1130 }),
    )?;
    capture(control, pid, &format!("displayspanel-arranged-{lang}"))?;
    let main = arrange_call(control, json!({ "action": "main", "id": 2 }))?;
    let a = arrange_state(control)?;
    check(
        &format!("{lang}: Set as Main moves the menu bar to the Studio Display"),
        main["changed"] == true && a["main"] == 2,
        a.to_string(),
    );
    capture(control, pid, &format!("displayspanel-main-{lang}"))?;
    arrange_call(control, json!({ "action": "apply", "fail": true }))?;
    sleep_ms(200);
    let a = arrange_state(control)?;
    let lines = state(control)?["window"]["lines"].to_string();
    check(
        &format!("{lang}: a refused Apply says so and keeps the draft"),
        a["applied"] == "failed" && a["changed"] == true && lines.contains("1001"),
        format!("{a} {lines}"),
    );
    capture(control, pid, &format!("displayspanel-error-{lang}"))?;
    arrange_call(control, json!({ "action": "reset" }))?;
    let a = arrange_state(control)?;
    check(
        &format!("{lang}: Reset goes back to the live arrangement"),
        a["changed"] == false && a["main"] == 1 && tile(&a, 3) == vec![1728., 0., 1920., 1080.],
        a.to_string(),
    );
    arrange_call(
        control,
        json!({ "action": "drag", "id": 3, "x": 10, "y": 1130 }),
    )?;
    arrange_call(control, json!({ "action": "main", "id": 3 }))?;
    arrange_call(control, json!({ "action": "apply" }))?;
    sleep_ms(300);
    let a = arrange_state(control)?;
    let real = arrange_call(control, json!({ "action": "apply" }));
    check(
        &format!("{lang}: Apply takes the made-up screens, the new main at 0,0"),
        a["applied"] == "done"
            && a["changed"] == false
            && a["main"] == 3
            && tile(&a, 3) == vec![0., 0., 1920., 1080.]
            && tile(&a, 1) == vec![0., -1117., 1728., 1117.],
        a.to_string(),
    );
    capture(control, pid, &format!("displayspanel-applied-{lang}"))?;
    check(
        &format!("{lang}: nothing left to apply"),
        real.is_ok() && arrange_state(control)?["applies"] == a["applies"],
        format!("{real:?}"),
    );
    control.call("debugShow", json!({ "surface": "displays-multi" }))?;
    let before = state(control)?["window"].clone();
    arrange_call(control, json!({ "action": "recall" }))?;
    let restored = arrange_state(control)?;
    check(
        &format!("{lang}: loading a saved arrangement only edits the draft"),
        before["arrangeButtons"]
            .as_array()
            .is_some_and(|buttons| buttons.contains(&json!("displays-recall")))
            && restored["changed"] == true
            && restored["valid"] == true
            && restored["main"] == 3
            && restored["applies"] == a["applies"],
        format!("{before} {restored}"),
    );
    Ok(())
}

/// The window's own picture, whatever covers it. Never captures when
/// desktop thumbnails are enabled or present.
fn capture(control: &Control, pid: u32, name: &str) -> Result<()> {
    let before = state(control)?;
    if before["window"]["source"] == "desktop" || before["window"]["desktopPreviews"] != 0 {
        check(
            &format!("{name}: refuse to capture while desktop thumbnails are active"),
            false,
            before["window"].to_string(),
        );
        return Ok(());
    }
    sleep_ms(100);
    let after = state(control)?;
    if after["window"]["source"] == "desktop" || after["window"]["desktopPreviews"] != 0 {
        check(
            &format!("{name}: refuse to capture while desktop thumbnails are active"),
            false,
            after["window"].to_string(),
        );
        return Ok(());
    }
    let Some(w) = window(pid) else {
        e2e_println!("  no window to capture for {name}");
        return Ok(());
    };
    fs_err::create_dir_all(out())?;
    let file = out().join(format!("{name}.png"));
    sh(
        "/usr/sbin/screencapture",
        &[
            "-x",
            "-o",
            "-l",
            &w.id.to_string(),
            file.to_str().unwrap_or_default(),
        ],
    )?;
    e2e_println!("  captured {}", file.display());
    Ok(())
}
