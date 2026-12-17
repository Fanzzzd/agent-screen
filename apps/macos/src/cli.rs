//! Command-line subcommands for `AgentScreen` (`mcp`, `colorsync`,
//! `permissions`, `state`, `diagnostics`, `--help`, `--version`).

use crate::{mac, state};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use std::ffi::OsString;

/// Agent Screen gives AI agents their own virtual displays.
///
/// Run without a subcommand to start the menu bar app. For a failing MCP
/// session, collect `get_diagnostics` in that session (see `docs/REPORTING_BUGS.md`).
#[derive(Parser)]
#[command(name = "AgentScreen")]
struct Cli {
    /// Open the setup window when starting the menu bar app
    #[arg(long, hide = true)]
    setup: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Bridge a USB iPhone's WebDriverAgent over Tailscale or EraMesh
    ShareIos(crate::phone::remote::ShareIosConfig),
    /// Serve the MCP pipe over stdio, or register/remove agent clients
    Mcp {
        /// Serve tools in this process over control protocol v1 (for tests)
        #[arg(long, hide = true)]
        v1: bool,
        #[command(subcommand)]
        command: Option<agent_screen_mcp::install::cli::Command>,
    },
    /// Inspect or manage the helper that keeps macOS's display list short
    Colorsync {
        #[arg(value_enum)]
        action: Option<ColorsyncAction>,
    },
    /// Manage Agent Screen's macOS privacy permissions
    Permissions {
        #[command(subcommand)]
        command: PermissionsCommand,
    },
    /// Inspect saved local state
    State {
        #[command(subcommand)]
        command: StateCommand,
    },
    /// Report this CLI and the responding app without starting it (for MCP issues use `get_diagnostics`; see `docs/REPORTING_BUGS.md`)
    Diagnostics {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum ColorsyncAction {
    Setup,
    Remove,
    Reclaim,
}

#[derive(Subcommand)]
enum PermissionsCommand {
    /// Clear Screen Recording, Accessibility and Input Monitoring entries, then reopen Settings
    Reset {
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum StateCommand {
    /// Print saved state records and database health as JSON (read-only)
    Dump {
        /// Instance name (same syntax as `AGENTSCREEN_INSTANCE`)
        #[arg(long, value_parser = state::parse_instance)]
        instance: Option<String>,
    },
}

fn build_command() -> clap::Command {
    Cli::command().version(agent_screen_mcp::diagnostics::version(env!(
        "CARGO_PKG_VERSION"
    )))
}

pub(crate) enum Launch {
    Exit(i32),
    Run { setup: bool },
}

fn is_launch_psn(arg: &std::ffi::OsStr) -> bool {
    let Some(rest) = arg.to_str().and_then(|s| s.strip_prefix("-psn_")) else {
        return false;
    };
    let Some((high, low)) = rest.split_once('_') else {
        return false;
    };
    !high.is_empty()
        && !low.is_empty()
        && high.bytes().all(|b| b.is_ascii_digit())
        && low.bytes().all(|b| b.is_ascii_digit())
}

fn strip_launch_psn<I, T>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let mut iter = args.into_iter().map(Into::into);
    let mut out = Vec::new();
    if let Some(bin) = iter.next() {
        out.push(bin);
    }
    // LaunchServices passes one `-psn_<high>_<low>` right after argv[0] on bundle launch.
    if let Some(first) = iter.next()
        && !is_launch_psn(&first)
    {
        out.push(first);
    }
    out.extend(iter);
    out
}

fn parse_args<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let matches = build_command().try_get_matches_from(strip_launch_psn(args))?;
    Cli::from_arg_matches(&matches)
}

/// `AgentScreen colorsync [setup|remove|reclaim]`: the helper that keeps
/// macOS's display registry short (ADR 0009, `mac::colorsync`).
fn colorsync(action: Option<ColorsyncAction>) -> i32 {
    use mac::colorsync::{self, Helper};
    let prompt = "Agent Screen wants to keep macOS's list of displays short, so the Mac doesn't stutter when displays change.";
    let result = match action {
        None => {
            return cli_out!("helper: {:?}\n", colorsync::helper()).map_or_else(|c| c, |()| 0);
        }
        Some(ColorsyncAction::Setup) => colorsync::set_up(prompt).map(|()| "set up".to_string()),
        Some(ColorsyncAction::Remove) => colorsync::remove(prompt).map(|()| "removed".to_string()),
        Some(ColorsyncAction::Reclaim) if colorsync::helper() == Helper::Ready => {
            colorsync::reclaim().map(|report| report.line)
        }
        Some(ColorsyncAction::Reclaim) => {
            Err("set the helper up first: AgentScreen colorsync setup".into())
        }
    };
    match result {
        Ok(done) => cli_out!("{done}\n").map_or_else(|c| c, |()| 0),
        Err(error) => {
            cli_err!("Agent Screen colorsync: {error}\n");
            1
        }
    }
}

/// `AgentScreen permissions reset [--yes]`: Settings' Reset Permissions
/// from Terminal. A running app runs the helper and quits; otherwise this
/// process starts it. Returns the exit code.
fn permissions_reset(yes: bool) -> i32 {
    use std::io::{BufRead, Write};
    // Refused here, as for a bare binary with no bundle id, nothing runs.
    if let Err(error) = mac::permissions::reset_script() {
        cli_err!("Agent Screen permissions: {error}\n");
        return 1;
    }
    if !yes {
        if let Err(code) = cli_out!(
            "This clears only Agent Screen's Screen Recording, Accessibility and Input Monitoring entries ({}), ends any open Agent Displays, and reopens Settings so you can turn them on again.\nReset? [y/N] ",
            mac::permissions::bundle_id()
        ) {
            return code;
        }
        let mut answer = String::new();
        std::io::stdin().lock().read_line(&mut answer).ok();
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            let _ = cli_out!("Nothing was reset.\n").ok();
            return 1;
        }
    }
    // The user confirmed above; the running app asks again in its own
    // Settings, so another process on the socket can't reset alone.
    let socket_gone =
        match std::os::unix::net::UnixStream::connect(agent_screen_mcp::endpoint::socket_path()) {
            Ok(mut socket) => {
                let request = serde_json::json!({
                    "id": 1,
                    "method": agent_screen_mcp::protocol::ControlMethod::ResetPermissions.as_ref(),
                    "params": { "confirmed": true },
                });
                let mut line = String::new();
                let replied = writeln!(socket, "{request}")
                    .and_then(|()| std::io::BufReader::new(&socket).read_line(&mut line));
                let reply: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                if replied.is_err() || reply.get("error").is_some_and(|e| !e.is_null()) {
                    cli_err!(
                        "Agent Screen permissions: the running app refused: {}\n",
                        reply["error"]["message"].as_str().unwrap_or("no reply")
                    );
                    return 1;
                }
                let printed = if reply["result"]["status"] == "confirm" {
                    cli_out!(
                        "Agent Screen's Settings asks too: press Reset & Reopen there to reset.\n"
                    )
                } else {
                    cli_out!("Agent Screen quits, resets its permissions and opens Settings.\n")
                };
                return printed.map_or_else(|c| c, |()| 0);
            }
            Err(e) => matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ),
        };
    // No app answers: this process runs the helper, which waits for it,
    // only when no copy of the app is alive, or it would reset under it.
    let running = mac::permissions::running_pids(&mac::permissions::bundle_id());
    if !agent_screen_model::tcc_reset::may_run_without_app(
        socket_gone,
        &running,
        std::process::id(),
    ) {
        cli_err!(
            "Agent Screen permissions: Agent Screen is running but doesn't answer (pid {running:?}). Quit it, open Agent Screen first, then try again.\n"
        );
        return 1;
    }
    match mac::permissions::reset_and_relaunch() {
        Ok(()) => cli_out!("Agent Screen's permissions reset now; Settings opens next.\n")
            .map_or_else(|c| c, |()| 0),
        Err(error) => {
            cli_err!("Agent Screen permissions: {error}\n");
            1
        }
    }
}

pub(crate) fn run() -> Launch {
    let parsed = match parse_args(std::env::args_os()) {
        Ok(cli) => cli,
        Err(err) => {
            err.print().ok();
            return Launch::Exit(err.exit_code());
        }
    };
    match parsed.command {
        Some(Command::ShareIos(config)) => {
            Launch::Exit(crate::phone::remote::share_ios_cli(config))
        }
        Some(Command::Diagnostics { json }) => {
            match agent_screen_mcp::diagnostics::run_cli(json, env!("CARGO_PKG_VERSION")) {
                Ok(report) => Launch::Exit(cli_out!("{report}").map_or_else(|c| c, |()| 0)),
                Err(error) => {
                    cli_err!("{error}\n");
                    Launch::Exit(1)
                }
            }
        }
        Some(Command::Colorsync { action }) => Launch::Exit(colorsync(action)),
        Some(Command::Permissions {
            command: PermissionsCommand::Reset { yes },
        }) => Launch::Exit(permissions_reset(yes)),
        Some(Command::State {
            command: StateCommand::Dump { instance },
        }) => Launch::Exit(state::dump_command(instance)),
        Some(Command::Mcp { v1, command }) => Launch::Exit(mcp_cli(v1, command)),
        None => Launch::Run {
            setup: parsed.setup,
        },
    }
}

fn mcp_cli(v1: bool, command: Option<agent_screen_mcp::install::cli::Command>) -> i32 {
    if let Some(command) = command {
        let exe = std::env::current_exe().unwrap_or_default();
        let env = agent_screen_mcp::install::Env::current();
        let out = agent_screen_mcp::install::cli::run(command, &exe, &env);
        return cli_out!("{}", out.text).map_or_else(|c| c, |()| out.code);
    }
    // `AgentScreen mcp`: the pipe a client starts over stdio. It forwards
    // the client's lines to the MCP host in the running app (ADR 0021).
    let served = if v1 {
        agent_screen_mcp::run_v1()
    } else {
        agent_screen_mcp::run(env!("CARGO_PKG_VERSION"))
    };
    match served {
        Ok(()) => 0,
        Err(error) => {
            cli_err!("Agent Screen mcp: {error}\n");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_diagnostics_mcp_and_permissions() {
        let help = build_command().render_long_help().to_string();
        insta::assert_snapshot!(help, @r###"
        Agent Screen gives AI agents their own virtual displays.

        Run without a subcommand to start the menu bar app. For a failing MCP session, collect `get_diagnostics` in that session (see `docs/REPORTING_BUGS.md`).

        Usage: AgentScreen [COMMAND]

        Commands:
          share-ios    Bridge a USB iPhone's WebDriverAgent over Tailscale or EraMesh
          mcp          Serve the MCP pipe over stdio, or register/remove agent clients
          colorsync    Inspect or manage the helper that keeps macOS's display list short
          permissions  Manage Agent Screen's macOS privacy permissions
          state        Inspect saved local state
          diagnostics  Report this CLI and the responding app without starting it (for MCP issues use `get_diagnostics`; see `docs/REPORTING_BUGS.md`)
          help         Print this message or the help of the given subcommand(s)

        Options:
          -h, --help
                  Print help (see a summary with '-h')

          -V, --version
                  Print version
        "###);
    }

    #[test]
    fn share_ios_parses_device_and_port_options_before_connecting() {
        for arg in ["--udid", "--bind", "--port", "--mjpeg-port"] {
            assert!(parse_args(["AgentScreen", "share-ios", arg]).is_err());
        }
        for invalid in ["0", "65536", "nan"] {
            assert!(parse_args(["AgentScreen", "share-ios", "--port", invalid]).is_err());
        }
        assert!(parse_args(["AgentScreen", "share-ios", "--bind", "[::1]", "--start-wda"]).is_ok());
        for args in [
            vec!["--port", "9100"],
            vec!["--port", "8100", "--mjpeg-port", "8100"],
        ] {
            let cli = parse_args(["AgentScreen", "share-ios"].into_iter().chain(args)).unwrap();
            let Some(Command::ShareIos(config)) = cli.command else {
                panic!("expected share-ios");
            };
            assert_eq!(crate::phone::remote::share_ios_cli(config), 2);
        }
    }

    #[test]
    fn non_utf8_argument_is_rejected_without_panicking() {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(vec![b'c', 0xff]);
        let err = parse_args([
            OsString::from("AgentScreen"),
            OsString::from("mcp"),
            OsString::from("install"),
            OsString::from("--client"),
            bad,
        ])
        .err()
        .expect("invalid utf-8 client arg fails cleanly");
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn version_does_not_duplicate_program_name() {
        let ver = build_command().render_version();
        assert!(
            ver.starts_with(concat!("AgentScreen ", env!("CARGO_PKG_VERSION"), " (")),
            "{ver}"
        );
        assert!(!ver.contains("Agent Screen"), "{ver}");
        assert!(ver.contains("get_diagnostics"), "{ver}");
    }

    #[test]
    fn permissions_and_state_validate_subcommands_and_flags() {
        assert!(parse_args(["AgentScreen", "permissions"]).is_err());
        assert!(parse_args(["AgentScreen", "permissions", "wipe"]).is_err());
        assert!(parse_args(["AgentScreen", "permissions", "reset", "--force"]).is_err());
        assert!(parse_args(["AgentScreen", "permissions", "reset", "--yes"]).is_ok());
        assert!(parse_args(["AgentScreen", "state"]).is_err());
        assert!(parse_args(["AgentScreen", "state", "dump", "--instance", "a/b"]).is_err());
        assert!(parse_args(["AgentScreen", "state", "dump", "--instance", "default"]).is_ok());
        assert!(parse_args(["AgentScreen", "-psn_0_12345"]).is_ok());
        assert!(
            parse_args(["AgentScreen", "-psn_0_12345", "--setup"])
                .unwrap()
                .setup
        );
        assert!(parse_args(["AgentScreen", "-psn_0_12345", "-psn_0_67890"]).is_err());
        assert!(parse_args(["AgentScreen", "-psn_foo"]).is_err());
        assert!(parse_args(["AgentScreen", "mcp", "install", "--client", "-psn_0_12345"]).is_err());
    }
}
