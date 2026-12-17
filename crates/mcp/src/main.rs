//! The MCP pipe on its own, for development. The app ships the same pipe
//! as `AgentScreen mcp`; `--v1` serves the tools in this process instead,
//! as MCP processes before the pipe did.

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::io::Write;

/// Agent Screen MCP stdio pipe. For a failing MCP session, collect `get_diagnostics` in that session.
#[derive(Parser)]
#[command(name = "agent-screen-mcp")]
struct Cli {
    /// Serve tools in this process over control protocol v1 (for tests)
    #[arg(long)]
    v1: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Report this CLI and the responding app without starting it; for MCP issues collect `get_diagnostics` (see `docs/REPORTING_BUGS.md`)
    Diagnostics {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

fn main() -> anyhow::Result<()> {
    let matches = Cli::command()
        .version(agent_screen_mcp::diagnostics::version(env!(
            "CARGO_PKG_VERSION"
        )))
        .get_matches();
    let cli = Cli::from_arg_matches(&matches)?;
    match cli.command {
        Some(Command::Diagnostics { json }) => {
            let report = agent_screen_mcp::diagnostics::run_cli(json, env!("CARGO_PKG_VERSION"))?;
            write!(std::io::stdout(), "{report}")?;
            Ok(())
        }
        None if cli.v1 => agent_screen_mcp::run_v1(),
        None => agent_screen_mcp::run(env!("CARGO_PKG_VERSION")),
    }
}
