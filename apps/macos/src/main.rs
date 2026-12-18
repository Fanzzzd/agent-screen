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
mod cli;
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
    clippy::disallowed_macros,
    clippy::disallowed_methods,
    clippy::disallowed_types,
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
                tracing::debug!("put_back_stranded skipped: {error}");
            }
        },
        hand_over_with_seq: |target, frame, display, gave, req_seq, cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, |_, cx| {
                    ui::shell::Shell::hand_over_with_seq(target, frame, display, gave, req_seq, cx);
                })
            {
                tracing::debug!("hand_over_with_seq skipped: {error}");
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
                tracing::debug!("agent_resumed skipped: {error}");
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
                tracing::debug!("capture_works skipped: {error}");
            }
        },
        setup_for_agent: |state, cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, |shell, cx| shell.setup_for_agent(state, cx))
            {
                tracing::debug!("setup_for_agent skipped: {error}");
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
                tracing::debug!("ask_reset_in_settings skipped: {error}");
            }
        },
        agent_ready: |client, cx| {
            if let Some(shell) = ui::shell::current()
                && let Err(error) = shell.update(cx, |shell, cx| shell.agent_ready(client, cx))
            {
                tracing::debug!("agent_ready skipped: {error}");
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
        logger::flush();
        // A panic off the main thread may unwind and leave the app running,
        // as one on a thread of ours or in a tokio task does. The main
        // thread then puts back what this cleanup took (#288); after an
        // abort it never runs.
        // SAFETY: pthread_main_np has no preconditions.
        if unsafe { libc::pthread_main_np() } == 0 {
            mac::native::main_async(|| {
                tracing::warn!("the app lives on after a panic: claims and state written again");
                crash::lived_on();
                mac::claims::republish();
                web::restore_state();
                mac::display::hold_again_after_panic();
            });
        }
    }));
}

fn start_logging() {
    logger::tracing_layer::install();
    if logger::debug_switch() {
        tracing::info!(
            "{}=1: debug lines on, also in {}",
            logger::DEBUG_SWITCH,
            logger::debug_file_path()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        );
    }
    if mac::click_diagnostics::enabled() {
        tracing::info!(target: mac::click_diagnostics::TARGET,
            "Viewer click diagnostics enabled. Metadata only; no text, titles, keys or screenshots. Stamps do not confirm that the app executed an action.");
    }
}

fn clean_up_after_last_launch() {
    // An app that died making a display left new displays extending.
    mac::display::restore_connect_policy();
    // One killed, or crashed past the panic hook, left its claim file.
    mac::claims::sweep_dead();
    // A crash, or a quit that wasn't clean, of the last launch: the crash
    // card offers to report it.
    crash::at_launch();
    tracing::debug!("language: {:?}", i18n::lang());
    // An update brings a newer skill: the copies `mcp install` wrote follow.
    std::thread::spawn(|| {
        let exe = std::env::current_exe().unwrap_or_default();
        for path in agent_screen_mcp::install::refresh_skills(&exe) {
            tracing::info!("skill updated to this version in {}", path.display());
        }
    });
}

fn main() {
    let reopen_setup = match cli::run() {
        cli::Launch::Exit(code) => std::process::exit(code),
        cli::Launch::Run { setup } => setup,
    };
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
    app.run(move |cx| start_app(cx, reopen_setup));
    phone::shutdown();
    logger::enter_direct_mode();
}

fn start_app(cx: &mut App, reopen_setup: bool) {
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
    cx.spawn(async move |cx: &mut AsyncApp| {
        if let Err(error) = ui::shell::start(&core, reopen_setup, cx).await {
            tracing::error!("Agent Screen: UI failed: {error}");
        }
        cx.update(|cx| {
            start_web_preview(cx);
            mac::update::start();
            app_menu(cx);
            start_control_socket(core, cx);
        });
    })
    .detach();
}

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
        Err(error) => tracing::warn!("web preview server failed to start: {error}"),
    }
}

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
        Err(error) => tracing::error!("Agent Screen: control socket failed: {error}"),
    }
}
