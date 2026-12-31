//! A Chromium browser the user already runs gets the agents' own instance
//! (#222, ADR 0022). `launch_app` with no arguments starts a second process
//! of the browser on Agent Screen's profile for agents, with the private
//! DevTools pipe, and opens its window on the Agent Display, showing
//! nothing on the user's screen and leaving the user's front app in front
//! through every launch, sampled every 50 ms. A click, typed text and a
//! click on a submit button reach its page as posted input. Another
//! `launch_app` opens its page through the pipe in the same instance, on the
//! display. A link from another app reaches the user's instance, not the
//! agents'. With only the agents' instance running, a page that opens with
//! no input of the user's stays there, and a link the user follows opens
//! in the user's browser (#235). As Agent Screen quits, it closes the agents' windows and quits
//! the instance. Touches no window of the user's browser.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e agentbrowser
//!
//! Chrome by default, which needs Chrome not running: the script starts a
//! stand-in for the user's Chrome on a throwaway profile, on the display,
//! first. Only a browser on `agent_browser::VERIFIED` runs; Dia isn't yet
//! and skips. Once verified, `E2E_BROWSER=Dia` with `E2E_DIA=1` checks the same beside your
//! running Dia, whose windows it never touches, and sends it no link: the
//! first launch passes no URL, the page opens through the agents' instance
//! after, and the test app runs with the shared fallback off, so a refusal
//! fails the test, records nothing and opens nothing in your Dia. Makes 1
//! display.

use std::process::ExitCode;
use std::sync::Arc;

use agent_screen_tests::agentbrowser_cases::{Log, browser, pids, serve, test};
use agent_screen_tests::{
    agents_profile_dir, e2e_eprintln, e2e_main, json, out, quit_profile, run, running_headed, skip,
    start_test_app, stop_test_app,
};

fn main() -> ExitCode {
    e2e_main(|| {
        let b = browser();
        let stand_in = b.app != "Dia";
        // Only a browser verified for it gets the agents' instance (ADR 0022);
        // Dia isn't yet, and would open in your own process.
        if !agent_screen_model::agent_browser::verified(b.bundle_id) {
            skip(&format!(
                "{} isn't on agent_browser::VERIFIED: it keeps the shared behavior, which this script doesn't cover",
                b.app
            ));
        }
        if !stand_in && std::env::var("E2E_DIA").as_deref() != Ok("1") {
            skip("E2E_DIA=1 isn't set: the Dia check starts a second Dia beside yours");
        }
        if !stand_in && pids(b.process).is_empty() {
            skip("Dia isn't running: this checks the agents' instance beside yours");
        }
        if stand_in && running_headed(b.process) {
            skip("Chrome is running; quit it to test with a stand-in for yours");
        }
        let log: Log = Arc::default();
        let port = match serve(log.clone()) {
            Ok(port) => port,
            Err(e) => {
                e2e_eprintln!("no loopback server: {e:#}");
                return ExitCode::FAILURE;
            }
        };
        let profile = agents_profile_dir(b.bundle_id);
        let user_profile = out().join("agentbrowser-user-profile");
        run(|| {
            // Beside your Dia, a refusal fails the test and records nothing,
            // never opening the window in your Dia.
            // A link Agent Screen forwards to "your" browser starts a headless
            // stand-in on its profile, never your own Chrome (#235).
            let users_args = json!([
                format!("--user-data-dir={}", user_profile.display()),
                "--headless=new",
                "--no-first-run",
                "--no-default-browser-check",
            ])
            .to_string();
            start_test_app(&[
                ("AGENTSCREEN_LANG", "en"),
                ("AGENTSCREEN_NO_SHARED_FALLBACK", "1"),
                ("AGENTSCREEN_USERS_BROWSER_ARGS", &users_args),
            ])?;
            let result = test(&b, stand_in, port, &log, &profile, &user_profile);
            quit_profile(&profile);
            if stand_in {
                quit_profile(&user_profile);
            }
            stop_test_app();
            result
        })
    })
}
