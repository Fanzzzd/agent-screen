//! Agent Screen Linux daemon, GPUI desktop shell, and MCP entrypoint.

#[cfg(target_os = "linux")]
mod control;
#[cfg(target_os = "linux")]
mod core;
mod linux;
#[cfg(target_os = "linux")]
mod state;
#[cfg(any(target_os = "linux", test))]
mod ui;
#[cfg(target_os = "linux")]
mod web;

use clap::{Parser, Subcommand};
use std::io::Write as _;
#[cfg(target_os = "linux")]
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(
    name = "agent-screen-linux",
    version = agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
    about = "Agent Screen daemon, desktop viewer, and MCP server for Linux"
)]
struct Cli {
    /// Run headless without opening the GPUI desktop shell, tray, or Peek overlay.
    #[arg(long)]
    headless: bool,
    /// Open the Desktop Viewer window immediately on startup.
    #[arg(long)]
    open_viewer: bool,
    #[arg(long, hide = true)]
    smoke_exit_ms: Option<u64>,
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
    agent_screen_mcp::diagnostics::set_revision(
        agent_screen_revision::REVISION,
        agent_screen_revision::DIRTY,
    );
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
        None => run_daemon(cli.headless, cli.open_viewer, cli.smoke_exit_ms),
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
fn run_daemon(headless: bool, open_viewer: bool, smoke_exit_ms: Option<u64>) -> anyhow::Result<()> {
    init_logging();
    // Acquire exclusive instance lock BEFORE starting Web Preview or recovering
    // surviving compositors so a duplicate daemon cannot disturb live displays.
    let _instance_lock = match state::acquire_instance_lock() {
        Ok(lock) => lock,
        Err(err) if open_viewer && !headless && ui::has_host_display() => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            if runtime.block_on(linux::activation::present()) {
                return Ok(());
            }
            return Err(err);
        }
        Err(err) => return Err(err),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let shutdown = CancellationToken::new();
    let core = runtime.block_on(async {
        let _port = web::start().await?;
        let core = core::Core::new();
        core.recover_surviving_displays().await;
        Ok::<_, anyhow::Error>(core)
    })?;

    let sig_shutdown = shutdown.clone();
    runtime.spawn(async move {
        wait_for_shutdown_signal().await;
        tracing::info!("shutdown signal received");
        sig_shutdown.cancel();
    });

    let srv_core = core.clone();
    let srv_shutdown = shutdown.clone();
    let server_task = runtime.spawn(async move {
        let res = control::server::run(srv_core, srv_shutdown.clone()).await;
        srv_shutdown.cancel();
        res
    });

    if !headless && ui::has_host_display() {
        ui::run_desktop(
            core.clone(),
            runtime.handle(),
            &shutdown,
            ui::DesktopOptions {
                open_viewer_on_start: open_viewer,
                smoke_exit_after_ms: smoke_exit_ms,
            },
        );
    }

    let server_result = runtime.block_on(async {
        match server_task.await {
            Ok(res) => res,
            Err(err) => Err(anyhow::anyhow!("control server task panicked: {err}")),
        }
    });
    core.shutdown_all();
    web::delete_state();
    server_result
}

#[cfg(not(target_os = "linux"))]
fn run_daemon(
    _headless: bool,
    _open_viewer: bool,
    _smoke_exit_ms: Option<u64>,
) -> anyhow::Result<()> {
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
