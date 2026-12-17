//! Quit the test instance a stopped script left running.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e stop

use agent_screen_tests::e2e_eprintln;
use std::process::ExitCode;

fn main() -> ExitCode {
    if agent_screen_tests::instance().is_none() {
        e2e_eprintln!(
            "run with AGENTSCREEN_INSTANCE=e2e: without it this is your own Agent Screen"
        );
        return ExitCode::FAILURE;
    }
    agent_screen_tests::stop_test_app();
    ExitCode::SUCCESS
}
