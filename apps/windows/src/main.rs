//! Entrypoint for the Windows Agent Screen binary.

use std::process::ExitCode;

fn main() -> ExitCode {
    agent_screen_mcp::diagnostics::set_revision(
        agent_screen_revision::REVISION,
        agent_screen_revision::DIRTY,
    );
    ExitCode::from(agent_screen_windows::cli::run())
}
