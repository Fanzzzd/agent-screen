//! The Settings window, in English and Chinese: it opens at 760 × 660 and
//! stays that size on every pane, the wizard and the confirmations; Escape
//! closes an open confirmation before the window, and setup-close closes
//! it. Captures every pane (the long ones also scrolled to the end), the
//! three wizard steps, Needs You with made-up faults and a jump from it,
//! and each inline confirmation under target/e2e. It shows on the user's
//! screen and takes the keyboard for a few seconds.
//!
//!     AGENTSCREEN_INSTANCE=e2e E2E_NOW=1 cargo e2e settings

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Frame, capture, check, debug_pid, instance, json, run, sleep_ms, start_test_app,
    stop_test_app, windows_of,
};
use anyhow::{Context, Result};

const PANES: [&str; 6] = [
    "overview",
    "permissions",
    "autonomy",
    "agents",
    "displays",
    "updates",
];

fn main() -> ExitCode {
    if instance().is_none() || std::env::var_os("E2E_NOW").is_none() {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e E2E_NOW=1: the window shows on your screen");
        return ExitCode::FAILURE;
    }
    run(|| {
        let mut result = Ok(());
        for (i, lang) in ["en", "zh-Hans"].into_iter().enumerate() {
            stop_test_app();
            start_test_app(&[("AGENTSCREEN_LANG", lang)])?;
            if i == 0 {
                agent_screen_tests::countdown();
            }
            result = result.and(test(lang));
        }
        stop_test_app();
        result
    })
}

fn test(lang: &str) -> Result<()> {
    let control = Control::connect()?;
    let pid = debug_pid().context("no test app")?;
    let window = || -> Option<Frame> {
        windows_of(pid)
            .into_iter()
            .find(|w| w.width == 760.0 && w.layer == 0)
    };
    let tag = if lang == "en" { "en" } else { "zh" };
    let show = |surface: &str| -> Result<()> {
        control.call("debugShow", json!({ "surface": surface }))?;
        sleep_ms(500);
        Ok(())
    };
    let shot = |name: &str| -> Result<()> {
        match window() {
            Some(w) => {
                let _ = check(
                    &format!("{tag} {name}: the window stays 760 × 660"),
                    w.height == 660.0,
                    format!("{} × {}", w.width, w.height),
                );
                let file = capture(
                    &format!("settings-{tag}-{name}"),
                    [w.x, w.y, w.width, w.height],
                )?;
                println!("     {name}: {}", file.display());
            }
            None => {
                let _ = check(&format!("{tag} {name}: Settings is open"), false, "");
            }
        }
        Ok(())
    };

    show("settings")?;
    sleep_ms(700);
    check(&format!("{tag}: Settings opens"), window().is_some(), "");
    for pane in PANES {
        show(&format!("setup-pane-{pane}"))?;
        shot(pane)?;
        if matches!(pane, "agents" | "displays") {
            show("setup-scroll-end")?;
            shot(&format!("{pane}-end"))?;
        }
    }
    // The keyboard reaches the sidebar and the controls.
    show("setup-tab")?;
    show("setup-tab")?;
    shot("tab")?;

    // Needs You with made-up faults, then a click on Cursor's row: the
    // Agent pane, its row highlighted.
    show("setup-attention")?;
    shot("attention")?;
    // The highlight lasts 1.5 s: hide the sign first, then capture it
    // straight away.
    let hidden = agent_screen_tests::hide_sign();
    control.call(
        "debugShow",
        json!({ "surface": "setup-jump:client-cursor" }),
    )?;
    sleep_ms(150);
    shot("jump")?;
    drop(hidden);
    show("setup-close")?;

    for step in 1..=3 {
        show(&format!("setup-wizard-{step}"))?;
        shot(&format!("wizard-{step}"))?;
    }
    show("setup-close")?;

    for confirm in ["userdisplays", "unrestricted", "yolo", "restart"] {
        show(&format!("setup-confirm-{confirm}"))?;
        shot(&format!("confirm-{confirm}"))?;
    }
    show("setup-reset-confirm")?;
    shot("confirm-reset")?;
    // Escape closes the question first, then the window.
    show("setup-escape")?;
    check(
        &format!("{tag}: Escape closes the confirmation, not the window"),
        window().is_some(),
        "",
    );
    show("setup-escape")?;
    check(
        &format!("{tag}: a second Escape closes the window"),
        window().is_none(),
        "",
    );
    show("settings")?;
    show("setup-close")?;
    check(
        &format!("{tag}: setup-close closes it"),
        window().is_none(),
        "",
    );
    Ok(())
}
