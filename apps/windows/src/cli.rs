//! Command-line interface for the Windows Agent Screen binary (`mcp`, `diagnostics`, `state`).

use crate::control::server::{run_named_pipe_server, run_named_pipe_server_with_ready};
use crate::core::WindowsCore;
use crate::ui::{UiTab, run_desktop_app};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::ffi::OsString;
use std::io::Write as _;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Agent Screen for Windows: virtual displays and MCP control daemon.
#[derive(Parser)]
#[command(name = "AgentScreen")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Launch the GPUI desktop shell alongside the Named Pipe control daemon
    Ui {
        /// Initial tab (`peek`, `viewer`, `approvals`, `setup`)
        #[arg(long)]
        tab: Option<String>,
    },
    /// Run the headless Named Pipe control daemon without opening the desktop UI
    Serve,
    /// Serve the MCP pipe over stdio, or register/remove agent clients
    Mcp {
        /// Serve tools in this process over control protocol v1 (for tests)
        #[arg(long, hide = true)]
        v1: bool,
        #[command(subcommand)]
        command: Option<agent_screen_mcp::install::cli::Command>,
    },
    /// Report Windows driver, capture, and control diagnostics without starting the daemon
    Diagnostics {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Inspect saved local state
    State {
        #[command(subcommand)]
        command: StateCommand,
    },
}

#[derive(Subcommand)]
enum StateCommand {
    /// Print saved state records and database health as JSON (read-only)
    Dump {
        /// Instance name (same syntax as `AGENTSCREEN_INSTANCE`)
        #[arg(long)]
        instance: Option<String>,
    },
}

fn build_command() -> clap::Command {
    Cli::command().version(agent_screen_mcp::diagnostics::version(env!(
        "AGENTSCREEN_BUILD_VERSION"
    )))
}

fn parse_args<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let matches = build_command().try_get_matches_from(args)?;
    Cli::from_arg_matches(&matches)
}

fn write_stdout(text: &str) -> u8 {
    u8::from(std::io::stdout().write_all(text.as_bytes()).is_err())
}

fn write_stderr(text: &str) {
    std::io::stderr().write_all(text.as_bytes()).ok();
}

/// Run the CLI from process arguments and return an exit status byte.
pub fn run() -> u8 {
    let parsed = match parse_args(std::env::args_os()) {
        Ok(cli) => cli,
        Err(err) => {
            err.print().ok();
            return u8::try_from(err.exit_code()).unwrap_or(1);
        }
    };
    match parsed.command {
        Some(Command::Ui { tab }) => run_ui(tab.as_deref()),
        Some(Command::Serve) => run_daemon(),
        Some(Command::Mcp { v1, command }) => run_mcp(v1, command),
        Some(Command::Diagnostics { json }) => run_diagnostics(json),
        Some(Command::State {
            command: StateCommand::Dump { instance },
        }) => run_state_dump(instance.as_deref()),
        None => run_ui(None),
    }
}

fn run_mcp(v1: bool, command: Option<agent_screen_mcp::install::cli::Command>) -> u8 {
    if let Some(command) = command {
        let exe = std::env::current_exe().unwrap_or_default();
        let env = agent_screen_mcp::install::Env::current();
        let out = agent_screen_mcp::install::cli::run(command, &exe, &env);
        let _ = write_stdout(&out.text);
        return u8::try_from(out.code).unwrap_or(1);
    }
    let served = if v1 {
        agent_screen_mcp::run_v1()
    } else {
        agent_screen_mcp::run(env!("AGENTSCREEN_BUILD_VERSION"))
    };
    match served {
        Ok(()) => 0,
        Err(err) => {
            write_stderr(&format!("Agent Screen mcp: {err}\n"));
            1
        }
    }
}

fn run_diagnostics(json_output: bool) -> u8 {
    let core = WindowsCore::in_memory();
    let diag = core.diagnostics();
    if json_output {
        match serde_json::to_string_pretty(&diag) {
            Ok(text) => write_stdout(&format!("{text}\n")),
            Err(err) => {
                write_stderr(&format!("diagnostics serialization failed: {err}\n"));
                1
            }
        }
    } else {
        write_stdout(&format!(
            "Agent Screen Windows {}\nsudovda: {}\nwgc: {}\nactive displays: {}\n",
            env!("AGENTSCREEN_BUILD_VERSION"),
            if diag.sudovda_available {
                "ready"
            } else {
                "unavailable"
            },
            if diag.capture.wgc_supported {
                "ready"
            } else {
                "unavailable"
            },
            diag.active_displays,
        ))
    }
}

fn run_state_dump(instance: Option<&str>) -> u8 {
    let resolved = instance
        .map(ToOwned::to_owned)
        .or_else(agent_screen_mcp::endpoint::instance);
    let dir = crate::core::app_data_dir();
    let dump = agent_screen_store::Store::open(&dir, resolved.as_deref()).dump();
    match serde_json::to_string_pretty(&dump.to_json()) {
        Ok(text) => write_stdout(&format!("{text}\n")),
        Err(err) => {
            write_stderr(&format!("state dump failed: {err}\n"));
            1
        }
    }
}

fn run_ui(tab: Option<&str>) -> u8 {
    let initial_tab = match tab {
        Some(raw) => {
            if let Some(parsed) = UiTab::parse(raw) {
                parsed
            } else {
                write_stderr(&format!(
                    "unknown --tab value {raw:?} (expected peek, viewer, approvals, or setup)\n"
                ));
                return 2;
            }
        }
        None => UiTab::Peek,
    };
    #[cfg(windows)]
    if tab.is_none() && crate::win::window_style::present_existing() {
        return 0;
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .try_init()
        .ok();
    let instance = agent_screen_mcp::endpoint::instance();
    let core = Arc::new(WindowsCore::open(instance.as_deref()));
    let pipe = daemon_pipe_name();
    let shutdown = CancellationToken::new();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();

    let server_core = Arc::clone(&core);
    let server_shutdown = shutdown.clone();
    let server_pipe = pipe.clone();
    let server_thread = std::thread::Builder::new()
        .name("agent-screen-win-pipe".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    tracing::error!(%err, "failed to start Windows control runtime");
                    ready_tx.send(Err(err)).ok();
                    server_shutdown.cancel();
                    return;
                }
            };
            if let Err(err) = runtime.block_on(run_named_pipe_server_with_ready(
                server_pipe,
                server_core,
                server_shutdown.clone(),
                Some(ready_tx),
            )) {
                tracing::error!(%err, "Windows control pipe server stopped");
                server_shutdown.cancel();
            }
        });
    let server_handle = match server_thread {
        Ok(handle) => handle,
        Err(err) => {
            write_stderr(&format!("failed to start control server thread: {err}\n"));
            return 1;
        }
    };

    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            write_stderr(&format!(
                "failed to bind Windows control pipe {pipe:?}: {err}\nAnother Agent Screen daemon or UI instance may already be running.\n"
            ));
            shutdown.cancel();
            server_handle.join().ok();
            return 1;
        }
        Err(_) => {
            write_stderr("Windows control pipe server exited before signaling readiness\n");
            shutdown.cancel();
            server_handle.join().ok();
            return 1;
        }
    }

    run_desktop_app(core, shutdown.clone(), initial_tab);
    shutdown.cancel();
    server_handle.join().ok();
    0
}

fn run_daemon() -> u8 {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .try_init()
        .ok();
    let instance = agent_screen_mcp::endpoint::instance();
    let core = Arc::new(WindowsCore::open(instance.as_deref()));
    let pipe = daemon_pipe_name();
    let shutdown = CancellationToken::new();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            write_stderr(&format!("failed to start async runtime: {err}\n"));
            return 1;
        }
    };

    match runtime.block_on(run_named_pipe_server(pipe, core, shutdown)) {
        Ok(()) => 0,
        Err(err) => {
            write_stderr(&format!("Agent Screen daemon stopped: {err}\n"));
            1
        }
    }
}

fn daemon_pipe_name() -> String {
    #[cfg(windows)]
    {
        agent_screen_mcp::endpoint::pipe_name()
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_mcp_diagnostics_and_state_subcommands() {
        assert!(parse_args(["AgentScreen"]).is_ok());
        assert!(parse_args(["AgentScreen", "ui", "--tab", "setup"]).is_ok());
        assert!(parse_args(["AgentScreen", "serve"]).is_ok());
        assert!(parse_args(["AgentScreen", "mcp"]).is_ok());
        assert!(parse_args(["AgentScreen", "diagnostics", "--json"]).is_ok());
        assert!(parse_args(["AgentScreen", "state", "dump", "--instance", "e2e"]).is_ok());
    }
}
