//! The Displays window, through `debugShow` and `debugDisplaysState`. With
//! one e2e display up, the snapshot draws no tile of vendor 0x5353 (Agent
//! Displays) or 0x4145 (AeroSpace's closet), counts the hidden ones, and
//! classes the e2e display as this instance's. Each `displays-*` surface
//! renders in English and Chinese with its made-up diagnosis, its buttons
//! and its lines, and is captured under target/e2e. The real Universal
//! Control config decodes, or that check says why it doesn't. Read-only:
//! no button is pressed, System Settings is never opened, no pointer or
//! keyboard. The window shows on your screen for a few seconds.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e displayspanel
//!
//! Makes 1 display, once, in the English pass.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Frame, Value, check, debug_pid, instance, json, out, run, sh, sleep_ms,
    start_test_app, stop_test_app, windows_of,
};
use anyhow::{Context, Result};

/// Each surface: what its first diagnosis line says, in English, and the
/// buttons it shows.
const SURFACES: &[(&str, &str, &[&str])] = &[
    (
        "displays-ok",
        "uc: peer#1 linked to user display (main), right edge",
        &["displays-open"],
    ),
    (
        "displays-closet-link",
        "uc: peer#1 linked to closet display",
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
        "uc: peer#1 linked to closet display",
        &["displays-fix-open", "displays-fix-done"],
    ),
];

fn main() -> ExitCode {
    if instance().is_none() {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        let mut result = Ok(());
        for lang in ["en", "zh-Hans"] {
            stop_test_app();
            start_test_app(&[("AGENTSCREEN_LANG", lang)])?;
            let pid = debug_pid().context("no test app")?;
            let control = Control::connect()?;
            if lang == "en" {
                result = result.and(snapshot(&control));
            }
            agent_screen_tests::countdown();
            result = result.and(surfaces(&control, pid, lang));
            let _ = control.call("debugShow", json!({ "surface": "displays-close" }));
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
    let vendors: Vec<u64> = tiles.iter().filter_map(|t| t["vendor"].as_u64()).collect();
    check(
        "the window is closed, so the state is a fresh read",
        s["window"]["open"] == false,
        s["window"].to_string(),
    );
    check(
        "at least one tile, none of vendor 0x5353 or 0x4145",
        !tiles.is_empty() && vendors.iter().all(|v| *v != 0x5353 && *v != 0x4145),
        format!("vendors {vendors:x?}"),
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
        println!("  {line}");
    }
    let unreadable = diagnosis.iter().find(|l| l.contains("unreadable"));
    match unreadable {
        Some(line) => println!("SKIP the real config decodes: {line}"),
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
        .find(|w| w.width == 640.0 && w.layer == 0)
}

fn surfaces(control: &Control, pid: u32, lang: &str) -> Result<()> {
    // The real displays first: the window opens and reads.
    control.call("debugShow", json!({ "surface": "displays" }))?;
    sleep_ms(1200);
    let s = state(control)?;
    check(
        &format!("{lang}: displays opens and reads the real displays"),
        s["window"]["open"] == true
            && s["window"]["preview"].is_null()
            && s["window"]["reads"].as_u64().unwrap_or(0) >= 1
            && window(pid).is_some(),
        s["window"].to_string(),
    );
    capture(pid, &format!("displayspanel-real-{lang}"))?;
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
        check(
            &format!("{lang}: {surface} shows its made-up diagnosis"),
            w["preview"] == *surface && s["diagnosis"][0] == *first,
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
        capture(pid, &format!("displayspanel-{surface}-{lang}"))?;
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

/// The window's own picture, whatever covers it.
fn capture(pid: u32, name: &str) -> Result<()> {
    let Some(w) = window(pid) else {
        println!("  no window to capture for {name}");
        return Ok(());
    };
    std::fs::create_dir_all(out())?;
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
    println!("  captured {}", file.display());
    Ok(())
}
