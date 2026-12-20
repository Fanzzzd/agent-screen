//! Entrypoint for the Windows Agent Screen binary.

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(agent_screen_windows::cli::run())
}
