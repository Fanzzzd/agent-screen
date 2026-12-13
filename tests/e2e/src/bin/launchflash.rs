//! An app `launch_app` starts doesn't show its first window on your screen
//! (#358). Field starts LAUNCHES times (default 10) in each of three ways
//! an app shows its first window: made key, ordered front without being
//! key, as a sign-in app does, and with the app activating itself first.
//! Each start is watched on your main display every 5 ms; the run's watch
//! of all your displays checks the rest. No pointer.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e launchflash
//!     MODES=activate LAUNCHES=20 ...   one way, more starts
//!
//! The first two must never show. The third is measured, not judged: an
//! app that comes to the front as it starts, by itself or because macOS
//! gives it the front, as when a system alert was frontmost, is shown
//! again although it started hidden. It shows its window in the same turn
//! of its main thread that first answers Accessibility, so no move gets
//! there first: on 2026-12-03 it showed in 6 of 10 starts, 78 to 132 ms.
//! While a macOS prompt is the front app, the run is skipped when it would
//! check either of the first two, since macOS may then give a start the
//! front.
//!
//! Makes 1 display and takes about a minute and a half.

use std::process::ExitCode;

use agent_screen_tests::{
    McpClient, allow_on_your_screen, check, env_usize, field_app, instance, json, kill_ours,
    now_ms, our_binary, pid_of, run, skip, sleep_ms, start_test_app, stop_test_app,
    system_alert_in_front, watch_flash,
};
use anyhow::{Context, Result};

/// How Field shows its first window, and whether a start may show it.
const MODES: [(&str, bool); 3] = [("key", false), ("regardless", false), ("activate", true)];

fn main() -> ExitCode {
    if instance().is_none() {
        agent_screen_tests::e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    // Before the app starts: a run that can't check the modes Agent Screen
    // controls is a skip, not a pass.
    if MODES
        .iter()
        .any(|&(mode, measured)| !measured && picks(mode))
        && system_alert_in_front()
    {
        skip(
            "a macOS prompt is the front app, and macOS may give a starting app the front then, \
             which shows its window whatever Agent Screen does",
        );
    }
    run(|| {
        let app = field_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        kill_ours(our_binary("Field"));
        let result = test(app.to_str().context("app path")?);
        kill_ours(our_binary("Field"));
        stop_test_app();
        result
    })
}

fn picks(mode: &str) -> bool {
    let chosen = std::env::var("MODES").unwrap_or_default();
    chosen.is_empty() || chosen.split(',').any(|m| m == mode)
}

fn test(app: &str) -> Result<()> {
    let session = format!("launchflash-{}", now_ms());
    let client = McpClient::start(&[("CLAUDE_CODE_SESSION_ID", &session)])?;
    let id = client
        .call("create_display", json!({ "title": "Launch flash" }))?
        .display_id()
        .context("display id")?;
    let launches = env_usize("LAUNCHES", 10);
    let result = (|| -> Result<()> {
        for (mode, measured) in MODES {
            if !picks(mode) {
                continue;
            }
            if measured {
                allow_on_your_screen(
                    "Field",
                    1000,
                    "an app that comes to the front as it starts shows before any move",
                );
            }
            let mut times = Vec::new();
            for _ in 0..launches {
                let (seen, reply) = watch_flash("Field", || {
                    client.tool(
                        "launch_app",
                        json!({
                            "display_id": id,
                            "app": app,
                            "environment": {
                                "FIELD_FRONT": mode,
                                "FIELD_LIFETIME_MS": "30000",
                            },
                        }),
                    )
                })?;
                // A launch that failed or showed no window would pass vacuously.
                if reply.is_error || reply.window().is_none() {
                    anyhow::bail!("{mode}: launch_app gave no window: {reply:?}");
                }
                times.push(if seen.windows > 0 {
                    seen.ms.max(1)
                } else {
                    seen.ms
                });
                kill_ours(our_binary("Field"));
                for _ in 0..50 {
                    if pid_of(&our_binary("Field").to_string_lossy()).is_none() {
                        break;
                    }
                    sleep_ms(100);
                }
            }
            let shown: Vec<String> = times
                .iter()
                .filter(|&&ms| ms > 0)
                .map(i64::to_string)
                .collect();
            let detail = format!(
                "{} of {} showed, ms: {}",
                shown.len(),
                times.len(),
                shown.join(" ")
            );
            if measured {
                agent_screen_tests::e2e_println!("measured {mode}: {detail}");
            } else {
                check(
                    &format!("{mode}: no start of Field showed on your main display"),
                    shown.is_empty(),
                    detail,
                );
            }
        }
        Ok(())
    })();
    client.call("end_display", json!({ "display_id": id })).ok();
    client.close();
    result
}
