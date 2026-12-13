//! Agent Screen: gives each AI agent session its own virtual display, so the
//! agent can operate GUI apps without taking over the user's screen, cursor
//! or keyboard.

// Before the modules, so the macros are in scope in each of them.
/// Write to stdout for a CLI subcommand and flush it. A closed pipe exits
/// cleanly; any other write or flush failure (such as ENOSPC on a redirected
/// dump) prints to stderr and returns `Err(1)`.
macro_rules! cli_out {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        match out.write_fmt(format_args!($($arg)*)).and_then(|()| out.flush()) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
            Err(err) => {
                cli_err!("Agent Screen: failed writing stdout: {err}\n");
                Err(1)
            }
        }
    }};
}

/// Write to stderr for a CLI subcommand's message to the user.
macro_rules! cli_err {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        write!(std::io::stderr(), $($arg)*).ok();
    }};
}

// First, so `tf!` is in scope in every module below.
#[macro_use]
mod i18n;
mod app_notes;
mod autonomy;
mod control;
mod core;
mod crash;
mod dismissal;
mod lifecycle;
mod loan;
mod logger;
#[cfg(target_os = "macos")]
mod mac;
mod num;
mod park_side;
#[cfg(target_os = "macos")]
#[cfg_attr(
    test,
    expect(
        clippy::cognitive_complexity,
        clippy::default_trait_access,
        clippy::float_cmp,
        clippy::many_single_char_names,
        clippy::print_stderr,
        clippy::print_stdout,
        clippy::uninlined_format_args,
        reason = "phone/ is deferred for parallel branch feat/simplify-usb-phone-setup"
    )
)]
#[expect(
    clippy::borrow_as_ptr,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::doc_markdown,
    clippy::explicit_iter_loop,
    clippy::ignored_unit_patterns,
    clippy::implicit_clone,
    clippy::items_after_statements,
    clippy::large_stack_arrays,
    clippy::let_underscore_must_use,
    clippy::needless_continue,
    clippy::or_fun_call,
    clippy::ptr_as_ptr,
    clippy::redundant_closure_for_method_calls,
    clippy::too_many_lines,
    clippy::undocumented_unsafe_blocks,
    clippy::unused_self,
    clippy::unwrap_used,
    clippy::use_self,
    unreachable_pub,
    unused_qualifications,
    reason = "phone/ is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
mod phone;
mod reports;
mod state;
mod transit;
mod try_once;
mod ui;
mod web;

// The domain rules live in their own crate, which builds on every platform.
use agent_screen_model::{keychord, model, numbers};

use control::server::{self, Event};
use futures::StreamExt;
use gpui::{ActivationPolicy, App, AppContext, AsyncApp};

const USAGE: &str = "Agent Screen gives AI agents their own virtual displays.

Usage:
  AgentScreen               start the menu bar app (open Agent Screen.app instead)
  AgentScreen mcp           the MCP server's pipe into the app, started by an agent client over stdio
  AgentScreen mcp status [--json]
                          which agent clients this Mac has and whether they run this copy
  AgentScreen mcp install [--client <id,...>] [--no-skill] [--dry-run] [--json]
                          register the MCP server with every client found, or the ones named
  AgentScreen mcp uninstall [--client <id,...>] [--dry-run] [--json]
                          remove the server's entry, leaving other servers and settings
  AgentScreen colorsync     whether the helper that keeps macOS's display list short is set up
  AgentScreen colorsync setup | remove | reclaim
                          set it up or remove it (asks for an administrator password),
                          or run it now
  AgentScreen permissions reset [--yes]
                          clear Agent Screen's Screen Recording, Accessibility and Input
                          Monitoring entries, then reopen it at Settings (ends open displays)
  AgentScreen state dump [--instance <name>]
                          print the saved state's records and their databases' health as JSON,
                          reading only
  AgentScreen diagnostics [--json]
                          report this CLI and the responding app without starting it
                          for the failing MCP process, use get_diagnostics in that session
  AgentScreen --version     print compiled package/build metadata (older-build fallback)
";

/// Register downward callbacks at the composition root so `mac`, `core`, and
/// production `control` never depend upward on higher layers (`ARCHITECTURE.md`).
fn register_layer_hooks() {
    mac::display::set_park_fillers_hook(core::park_fillers);
    mac::catch::set_reopen_user_input_hook(control::agent::note_reopen_user_input);
    mac::native::set_reopen_pid_activated_hook(control::agent::note_reopen_pid_activated);

    core::hooks::set_control_hooks(core::hooks::ControlHooks {
        release_hold: control::agent::release_hold,
        forget_display: control::agent::forget_display,
        catch_again: control::agent::catch_again,
        display_ended_turn: control::turn::display_ended,
        kick_turn: control::turn::kick,
        reconcile_ended_handovers: control::turn::reconcile_ended_handovers,
        forget_reopened: control::agent::forget_reopened,
        reopened_token: control::agent::reopened_token,
        reopened_can_return: control::agent::reopened_can_return,
    });

    core::hooks::set_ui_hooks(core::hooks::UiHooks {
        is_ready: || ui::shell::current().is_some(),
        send_home: |target, id, given, cx| {
            ui::shell::current()?
                .update(cx, |shell, cx| shell.send_home(target, id, given, cx))
                .ok()
        },
        send_home_if_there: |target, id, given, cx| {
            ui::shell::current()?
                .update(cx, |shell, cx| {
                    shell.send_home_if_there(target, id, given, cx)
                })
                .ok()
        },
        put_back_stranded: |display, cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) =
                    shell.update(cx, |_, cx| ui::shell::Shell::put_back_stranded(display, cx))
            {
                log::debug!("put_back_stranded skipped: {error}");
            }
        },
        hand_over_with_seq: |target, frame, display, gave, req_seq, cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, |_, cx| {
                    ui::shell::Shell::hand_over_with_seq(target, frame, display, gave, req_seq, cx);
                })
            {
                log::debug!("hand_over_with_seq skipped: {error}");
            }
        },
    });

    control::ui_bridge::set_ui_bridge(build_ui_bridge());
}

fn build_ui_bridge() -> control::ui_bridge::UiBridge {
    control::ui_bridge::UiBridge {
        agent_resumed: |id, why, cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, |shell, cx| shell.agent_resumed(id, why, cx))
            {
                log::debug!("agent_resumed skipped: {error}");
            }
        },
        send_home: |target, id, given, cx| {
            let shell =
                ui::shell::current().ok_or_else(|| server::ControlError::failed("no UI"))?;
            shell
                .update(cx, |shell, cx| shell.send_home(target, id, given, cx))
                .map_err(|e| server::ControlError::failed(e.to_string()))
        },
        ui_available: || ui::shell::current().is_some(),
        sync_glow: |cx| {
            ui::shell::current()
                .and_then(|shell| shell.update(cx, ui::shell::Shell::sync_glow).ok())
                .unwrap_or(false)
        },
        capture_works: |cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, ui::shell::Shell::capture_works)
            {
                log::debug!("capture_works skipped: {error}");
            }
        },
        setup_for_agent: |state, cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, |shell, cx| shell.setup_for_agent(state, cx))
            {
                log::debug!("setup_for_agent skipped: {error}");
            }
        },
        report_context: |cx| {
            let shell =
                ui::shell::current().ok_or_else(|| server::ControlError::failed("no UI"))?;
            shell
                .update(cx, |shell, _| control::ui_bridge::ReportContextSnapshot {
                    automatic: shell.reports.automatic,
                    consent: shell.reports.consent,
                    aerospace: shell.aerospace_running(),
                })
                .map_err(|e| server::ControlError::failed(e.to_string()))
        },
        file_report: |filing, via, cx| {
            let shell =
                ui::shell::current().ok_or_else(|| server::ControlError::failed("no UI"))?;
            shell
                .update(cx, |shell, cx| shell.file_report(filing, via, cx))
                .map_err(|e| server::ControlError::failed(e.to_string()))
        },
        ask_reset_in_settings: |cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, ui::shell::Shell::ask_reset_in_settings)
            {
                log::debug!("ask_reset_in_settings skipped: {error}");
            }
        },
        agent_ready: |client, cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, |shell, cx| shell.agent_ready(client, cx))
            {
                log::debug!("agent_ready skipped: {error}");
            }
        },
        stream_available: || ui::stream::global().is_some(),
        stream_want: |id, who, fps, px, cx| {
            let Some(streams) = ui::stream::global() else {
                return false;
            };
            streams.update(cx, |s, cx| s.want(id, who, fps, px, cx));
            true
        },
        stream_latest: |id, cx| {
            ui::stream::global().and_then(|s| s.read_with(cx, |s, _| s.latest(id)))
        },
    }
}

/// The arguments as text, with U+FFFD for bytes that aren't UTF-8:
/// `std::env::args` panics on such an argument, before the CLI can say what
/// is wrong with it.
fn lossy_args(args: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    args.map(|a| a.to_string_lossy().into_owned()).collect()
}

/// `AgentScreen colorsync [setup|remove|reclaim]`: the helper that keeps
/// macOS's display registry short (ADR 0009, `mac::colorsync`).
fn colorsync(command: Option<&str>) -> i32 {
    use mac::colorsync::{self, Helper};
    let prompt = "Agent Screen wants to keep macOS's list of displays short, so the Mac doesn't stutter when displays change.";
    let result = match command {
        None => {
            return cli_out!("helper: {:?}\n", colorsync::helper()).map_or_else(|c| c, |()| 0);
        }
        Some("setup") => colorsync::set_up(prompt).map(|()| "set up".to_string()),
        Some("remove") => colorsync::remove(prompt).map(|()| "removed".to_string()),
        Some("reclaim") if colorsync::helper() == Helper::Ready => {
            colorsync::reclaim().map(|report| report.line)
        }
        Some("reclaim") => Err("set the helper up first: AgentScreen colorsync setup".into()),
        Some(other) => Err(format!("unknown command {other}")),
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
fn permissions_cli(args: &[String]) -> i32 {
    use std::io::{BufRead, Write};
    let yes = match args {
        [reset] if reset == "reset" => false,
        [reset, yes] if reset == "reset" && (yes == "--yes" || yes == "-y") => true,
        _ => {
            cli_err!("Usage: AgentScreen permissions reset [--yes]\n");
            return 2;
        }
    };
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
                    "method": "resetPermissions",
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

gpui::actions!(agent_screen, [OpenSetup, HideApp, QuitApp]);

/// The menu bar macOS shows while Agent Screen is the active app, as with
/// the setup window in front. No shortcuts: keys typed in the Viewer go to
/// the agent's app, and Command-Q there must not quit Agent Screen.
fn app_menu(cx: &mut App) {
    use gpui::{Menu, MenuItem};
    use i18n::t;
    cx.on_action(|_: &OpenSetup, _| {
        mac::native::send(mac::native::Native::Menu(
            mac::native::MenuAction::OpenSettings,
        ));
    });
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &QuitApp, cx| cx.quit());
    cx.set_menus(vec![Menu {
        name: "Agent Screen".into(),
        items: vec![
            MenuItem::action(t("Settings…", "设置…"), OpenSetup),
            MenuItem::separator(),
            MenuItem::action(t("Hide Agent Screen", "隐藏 Agent Screen"), HideApp),
            MenuItem::separator(),
            MenuItem::action(t("Quit Agent Screen", "退出 Agent Screen"), QuitApp),
        ],
        disabled: false,
    }]);
}

/// A subcommand that doesn't start the app: its exit code, or `None` to go
/// on to start it.
fn cli() -> Option<i32> {
    match std::env::args().nth(1).as_deref() {
        Some("--help" | "-h" | "help") => Some(cli_out!("{USAGE}").map_or_else(|c| c, |()| 0)),
        Some("--version" | "-V") => Some(
            cli_out!(
                "{}\n",
                agent_screen_mcp::diagnostics::version(env!("CARGO_PKG_VERSION"))
            )
            .map_or_else(|c| c, |()| 0),
        ),
        Some("diagnostics") => {
            match agent_screen_mcp::diagnostics::cli(
                &std::env::args().skip(2).collect::<Vec<_>>(),
                env!("CARGO_PKG_VERSION"),
            ) {
                Ok(report) => Some(cli_out!("{report}").map_or_else(|c| c, |()| 0)),
                Err(error) => {
                    cli_err!("{error}\n");
                    Some(2)
                }
            }
        }
        // --setup: reopened from the setup window, which shows again.
        Some("colorsync") => Some(colorsync(std::env::args().nth(2).as_deref())),
        Some("permissions") => {
            let args: Vec<String> = lossy_args(std::env::args_os().skip(2));
            Some(permissions_cli(&args))
        }
        Some("state") => {
            let args: Vec<String> = lossy_args(std::env::args_os().skip(2));
            match args.split_first() {
                Some((dump, rest)) if dump == "dump" => Some(state::dump_command(rest)),
                _ => {
                    cli_err!("Agent Screen: state takes dump\n\n{USAGE}");
                    Some(2)
                }
            }
        }
        Some(other) if other != "mcp" && other != "--setup" && !other.starts_with("-psn") => {
            cli_err!("Agent Screen: unknown argument {other}\n\n{USAGE}");
            Some(2)
        }
        _ => mcp_cli(),
    }
}

/// `AgentScreen mcp ...`: the exit code of the client config commands or
/// of the stdio pipe, or `None` when this isn't an `mcp` command.
fn mcp_cli() -> Option<i32> {
    // `AgentScreen mcp status | install | uninstall`: the agent clients'
    // configs, read and edited by the registry in `install`.
    let args = lossy_args(std::env::args_os());
    let arg = |n: usize| args.get(n).cloned();
    if arg(1).as_deref() == Some("mcp")
        && let Some(command) = arg(2)
    {
        let exe = std::env::current_exe().unwrap_or_default();
        let rest = &args[3.min(args.len())..];
        let env = agent_screen_mcp::install::Env::current();
        if let Some(out) = agent_screen_mcp::install::cli::run(&command, rest, &exe, &env) {
            if out.code == 2 {
                cli_err!("{}", out.text);
                return Some(out.code);
            }
            return Some(cli_out!("{}", out.text).map_or_else(|c| c, |()| out.code));
        }
    }
    // `AgentScreen mcp`: the pipe a client starts over stdio. It forwards
    // the client's lines to the MCP host in the running app (ADR 0021).
    if arg(1).as_deref() == Some("mcp") {
        // `--v1` serves the tools in this process, as before the pipe: for
        // the v1 compatibility test only.
        let served = if arg(2).as_deref() == Some("--v1") {
            agent_screen_mcp::run_v1()
        } else {
            agent_screen_mcp::run(env!("CARGO_PKG_VERSION"))
        };
        return Some(match served {
            Ok(()) => 0,
            Err(error) => {
                cli_err!("Agent Screen mcp: {error}\n");
                1
            }
        });
    }
    None
}

/// What a panic does: the log keeps it, and the app puts back what it
/// changed outside itself.
fn install_panic_hook() {
    // A panic in an AppKit callback can't unwind and aborts the app, and
    // the crash report keeps no message: the log keeps it, and where.
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        // First: the next launch offers to report it (#379).
        crash::write_panic(info, &backtrace);
        logger::enter_direct_mode();
        lifecycle::critical_line(&format!("panic: {info}\n{backtrace}"));
        let _ = lifecycle::flush();
        report(info);
        mac::display::restore_connect_policy_after_panic();
        mac::claims::delete();
        web::delete_state();
        log::logger().flush();
        // A panic off the main thread may unwind and leave the app running,
        // as one on a thread of ours or in a tokio task does. The main
        // thread then puts back what this cleanup took (#288); after an
        // abort it never runs.
        // SAFETY: pthread_main_np has no preconditions.
        if unsafe { libc::pthread_main_np() } == 0 {
            mac::native::main_async(|| {
                log::warn!("the app lives on after a panic: claims and state written again");
                crash::lived_on();
                mac::claims::republish();
                web::restore_state();
                mac::display::hold_again_after_panic();
            });
        }
    }));
}

/// Route the logger, and say when the debug switches are on.
fn start_logging() {
    log::set_logger(&logger::Logger).ok();
    log::set_max_level(log::LevelFilter::Debug);
    if logger::debug_switch() {
        log::info!(
            "{}=1: debug lines on, also in {}",
            logger::DEBUG_SWITCH,
            logger::debug_file_path()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
    }
    if mac::click_diagnostics::enabled() {
        log::info!(target: mac::click_diagnostics::TARGET,
            "Viewer click diagnostics enabled. Metadata only; no text, titles, keys or screenshots. Stamps do not confirm that the app executed an action.");
    }
}

/// What the last launch left behind, put right before this one starts.
fn clean_up_after_last_launch() {
    // An app that died making a display left new displays extending.
    mac::display::restore_connect_policy();
    // One killed, or crashed past the panic hook, left its claim file.
    mac::claims::sweep_dead();
    // A crash, or a quit that wasn't clean, of the last launch: the crash
    // card offers to report it.
    crash::at_launch();
    log::debug!("language: {:?}", i18n::lang());
    // An update brings a newer skill: the copies `mcp install` wrote follow.
    std::thread::spawn(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        for path in agent_screen_mcp::install::refresh_skills(&exe) {
            log::info!("skill updated to this version in {}", path.display());
        }
    });
}

fn main() {
    if let Some(code) = cli() {
        std::process::exit(code);
    }
    // One app per user: another one answering on the control socket owns
    // the displays and the menu bar icon.
    #[cfg(unix)]
    if std::os::unix::net::UnixStream::connect(agent_screen_mcp::endpoint::socket_path()).is_ok() {
        cli_err!("Agent Screen is already running.\n");
        return;
    }
    start_logging();
    install_panic_hook();
    clean_up_after_last_launch();
    let platform = gpui_platform::current_platform(false);
    // A menu bar app: in the Dock only while the setup window is open
    // (`Shell::open_setup`). Starting it doesn't activate it.
    platform.set_activation_policy(ActivationPolicy::Accessory);
    let app = gpui::Application::with_platform(platform).with_assets(ui::theme::Assets);
    // A click on the Dock icon, or opening the app again, shows the setup
    // window: permissions, the agents it is connected to, and AeroSpace.
    app.on_reopen(|_| {
        mac::native::send(mac::native::Native::Menu(
            mac::native::MenuAction::OpenSettings,
        ));
    });
    app.run(start_app);
    phone::shutdown();
    logger::enter_direct_mode();
}

/// Everything the app starts once its event loop runs.
fn start_app(cx: &mut App) {
    // Displays an abort removed fall between this line and the last
    // one before it.
    lifecycle::line(&format!(
        "app started pid={} version={} channel={}",
        std::process::id(),
        agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
        mac::update::channel().as_str()
    ));
    // Never trigger macOS permission prompts at launch; Settings guides
    // the user through System Settings directly.
    mac::permissions::screen_recording_at_launch();
    mac::ax::set_global_timeout();
    register_layer_hooks();
    let core = cx.new(|_| core::Core::new());
    core::watch_alerts(core.clone(), cx);
    core::watch_colorsync(core.clone(), cx);
    core::watch_idle(core.clone(), cx);
    core::watch_uc(core.clone(), cx);
    if let Err(error) = ui::shell::start(&core, cx) {
        log::error!("Agent Screen: UI failed: {error}");
    }
    start_web_preview(cx);
    mac::update::start();
    app_menu(cx);
    start_control_socket(core, cx);
}

/// Serve the web preview, and answer its feeds' subscriptions.
fn start_web_preview(cx: &mut App) {
    match web::start() {
        Ok(mut web_events) => {
            cx.spawn(async move |cx: &mut AsyncApp| {
                while let Some(event) = web_events.next().await {
                    match event {
                        web::Event::Subscribe {
                            display,
                            fps,
                            pixels,
                            reply,
                        } => {
                            let latest = cx.update(|cx| {
                                ui::stream::global().map(|streams| {
                                    streams.update(cx, |s, cx| {
                                        s.subscribe_web(display, fps, pixels, cx)
                                    })
                                })
                            });
                            reply.send(latest).ok();
                        }
                        web::Event::Unsubscribe { display } => {
                            cx.update(|cx| {
                                if let Some(streams) = ui::stream::global() {
                                    streams.update(cx, |s, cx| {
                                        s.want(display, "web", 0, (0, 0), cx);
                                    });
                                }
                            });
                        }
                    }
                }
            })
            .detach();
        }
        Err(error) => log::warn!("web preview server failed to start: {error}"),
    }
}

/// Listen on the control socket, and hand each request to the agent
/// handlers.
fn start_control_socket(core: gpui::Entity<core::Core>, cx: &mut App) {
    match server::start() {
        Ok(mut events) => {
            cx.spawn(async move |cx: &mut AsyncApp| {
                while let Some(event) = events.next().await {
                    match event {
                        Event::Request {
                            connection,
                            method,
                            params,
                            reply,
                        } => {
                            let core = core.clone();
                            cx.spawn(async move |cx: &mut AsyncApp| {
                                let result = control::agent::handle(
                                    core.clone(),
                                    connection,
                                    &method,
                                    params,
                                    cx,
                                )
                                .await;
                                // Before the reply: an abort right after
                                // it still leaves what it made or launched.
                                core.read_with(cx, |core, _| {
                                    server::keep_ledger(&core.displays);
                                });
                                reply.send(result).ok();
                            })
                            .detach();
                        }
                        Event::Closed { connection } => {
                            core.update(cx, |core, cx| {
                                core.connection_closed(connection, cx);
                                server::keep_ledger(&core.displays);
                            });
                        }
                    }
                }
            })
            .detach();
        }
        Err(error) => log::error!("Agent Screen: control socket failed: {error}"),
    }
}

#[cfg(test)]
mod cli_tests {
    #[test]
    fn help_names_the_supported_diagnostics_paths() {
        assert!(super::USAGE.contains("AgentScreen diagnostics [--json]"));
        assert!(super::USAGE.contains("get_diagnostics"));
        assert!(super::USAGE.contains("AgentScreen --version"));
        let help =
            agent_screen_mcp::diagnostics::cli(&["--help".into()], env!("CARGO_PKG_VERSION"))
                .unwrap();
        assert!(help.contains("REPORTING_BUGS.md"));
    }

    #[test]
    fn an_argument_that_isnt_utf8_reaches_the_cli() {
        use std::os::unix::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_vec(vec![b'c', 0xff]);
        let args = super::lossy_args(
            [
                "AgentScreen".into(),
                "mcp".into(),
                "install".into(),
                "--client".into(),
                bad,
            ]
            .into_iter(),
        );
        assert_eq!(args[4], "c\u{fffd}");
        let env = agent_screen_mcp::install::Env::for_home(std::env::temp_dir().join("as-none"));
        let out = agent_screen_mcp::install::cli::run(
            &args[2],
            &args[3..],
            std::path::Path::new("/x"),
            &env,
        )
        .unwrap();
        assert_eq!(out.code, 2);
        assert!(
            out.text
                .contains("unknown client c\u{fffd}; the clients are claude-code")
        );
    }

    #[test]
    fn help_lists_the_mcp_commands() {
        assert!(super::USAGE.contains(agent_screen_mcp::install::cli::USAGE));
        assert!(super::USAGE.contains("AgentScreen permissions reset [--yes]"));
    }

    #[test]
    fn permissions_takes_only_reset() {
        assert_eq!(super::permissions_cli(&[]), 2);
        assert_eq!(super::permissions_cli(&["wipe".into()]), 2);
        assert_eq!(
            super::permissions_cli(&["reset".into(), "--force".into()]),
            2
        );
    }
}
