//! The Settings window, in English and Chinese: it opens at 760 × 660 and
//! stays that size on every pane, the wizard and the confirmations; Escape
//! closes an open confirmation before the window, and setup-close closes
//! it. A question is gone after the close button, Reset's after its pane
//! is left, and none opens from the menu while permissions miss. Captures every pane (the long ones also scrolled to the end), the
//! three wizard steps, Needs You with made-up faults and a jump from it,
//! and each inline confirmation under target/e2e. It shows on the user's
//! screen and takes the keyboard for a few seconds.
//!
//!     AGENTSCREEN_INSTANCE=e2e E2E_NOW=1 cargo e2e settings

#![expect(
    clippy::float_cmp,
    reason = "window frames are whole points read back from the system, so exact equality is the check"
)]

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Frame, capture_window, check, debug_pid, e2e_eprintln, e2e_println, instance, json,
    run, sleep_ms, start_test_app, stop_test_app, windows_of,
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
        e2e_eprintln!(
            "run with AGENTSCREEN_INSTANCE=e2e E2E_NOW=1: the window shows on your screen"
        );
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
            let this = test(lang);
            result = result.and(this);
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
                let file = capture_window(&format!("settings-{tag}-{name}"), w.id)?;
                e2e_println!("     {name}: {}", file.display());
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
    // The highlight lasts 1.5 s: capture it straight away.
    control.call(
        "debugShow",
        json!({ "surface": "setup-jump:client-cursor" }),
    )?;
    sleep_ms(150);
    shot("jump")?;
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
    // The red close button forgets the open question: reopened, Escape
    // closes the window.
    show("setup-confirm-yolo")?;
    show("setup-window-close")?;
    check(
        &format!("{tag}: the close button closes it"),
        window().is_none(),
        "",
    );
    show("settings")?;
    show("setup-escape")?;
    check(
        &format!("{tag}: reopened after the close button, no question is left"),
        window().is_none(),
        "",
    );
    // Reset Permissions' question ends when its pane is left.
    show("setup-reset-confirm")?;
    show("setup-pane-overview")?;
    show("setup-escape")?;
    check(
        &format!("{tag}: leaving Permissions ends Reset's question"),
        window().is_none(),
        "",
    );
    // From the menu while permissions miss: Settings opens at the setup,
    // with no question hidden behind it.
    show("setup-wizard-1")?;
    let r = control.call("debugShow", json!({ "surface": "autonomy-yolo" }))?;
    sleep_ms(500);
    check(
        &format!("{tag}: YOLO asks nothing while permissions miss"),
        r["confirming"] == false && r["mode"] != "yolo",
        r.to_string(),
    );
    show("setup-escape")?;
    check(
        &format!("{tag}: so Escape closes the setup"),
        window().is_none(),
        "",
    );

    check_revocation(tag, &control, window, show)
}

fn check_revocation(
    tag: &str,
    control: &Control,
    window: impl Fn() -> Option<Frame>,
    show: impl Fn(&str) -> Result<()>,
) -> Result<()> {
    show("settings")?;
    show("setup-close")?;
    check(
        &format!("{tag}: setup-close closes it"),
        window().is_none(),
        "",
    );
    for (surface, permission) in [
        ("pretend-screen-off", "Screen Recording"),
        ("pretend-ax-off", "Accessibility"),
    ] {
        for _ in 0..2 {
            show(surface)?;
            for open in [true, false] {
                let refused = control.send("screenshot", json!({ "sessionKey": "settings" }))?;
                let error = refused.error.context("expected a permission error")?;
                sleep_ms(200);
                check(
                    &format!("{tag}: {permission} missing, Settings open = {open}"),
                    error.code == "permission"
                        && error.message.contains(permission)
                        && window().is_some() == open,
                    error.message,
                );
                if open {
                    show("setup-close")?;
                }
            }
            show("pretend-clear")?;
        }
    }
    Ok(())
}
