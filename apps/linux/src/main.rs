//! Agent Screen Linux headless core daemon and MCP entrypoint.

#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod core;
mod linux;
#[cfg(target_os = "linux")]
mod state;
#[cfg(target_os = "linux")]
mod web;

use clap::{Parser, Subcommand};
use std::io::Write as _;
#[cfg(target_os = "linux")]
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(
    name = "agent-screen-linux",
    version,
    about = "Agent Screen headless daemon and MCP server for Linux"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the MCP stdio server connected to the local Agent Screen daemon.
    Mcp,
    /// Print diagnostic information about this Linux installation.
    Diagnostics,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Mcp) => {
            agent_screen_mcp::run(env!("CARGO_PKG_VERSION")).map_err(|e| anyhow::anyhow!("{e}"))
        }
        Some(Command::Diagnostics) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let report = runtime.block_on(async {
                agent_screen_mcp::diagnostics::collect(
                    agent_screen_mcp::diagnostics::Collector::Cli,
                    env!("CARGO_PKG_VERSION"),
                )
                .await
                .to_json()
            });
            let mut out = std::io::stdout().lock();
            writeln!(out, "{}", serde_json::to_string_pretty(&report)?)?;
            Ok(())
        }
        None => run_daemon(),
    }
}

#[cfg(target_os = "linux")]
fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init()
        .ok();
}

#[cfg(target_os = "linux")]
fn run_daemon() -> anyhow::Result<()> {
    init_logging();
    // Acquire exclusive instance lock BEFORE starting Web Preview or recovering
    // surviving compositors so a duplicate daemon cannot disturb live displays.
    let _instance_lock = state::acquire_instance_lock()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let _port = web::start().await?;
        let core = core::Core::new();
        core.recover_surviving_displays().await;

        let shutdown = CancellationToken::new();
        let sig_shutdown = shutdown.clone();
        tokio::spawn(async move {
            wait_for_shutdown_signal().await;
            tracing::info!("shutdown signal received");
            sig_shutdown.cancel();
        });

        let result = control::server::run(core.clone(), shutdown).await;
        core.shutdown_all();
        web::delete_state();
        result
    })
}

#[cfg(not(target_os = "linux"))]
fn run_daemon() -> anyhow::Result<()> {
    anyhow::bail!("agent-screen-linux daemon is supported on Linux only")
}

#[cfg(target_os = "linux")]
async fn wait_for_shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = async {
            if let Some(ref mut s) = term {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {}
    }
}
