//! Test-only control methods (`debugTakeover`, `debugShow`, ...). Enabled
//! only in debug builds or with `AGENTSCREEN_DEBUG=1` (for measuring a
//! release build). `agent_screen_model::debug_gate` decides which method
//! each build and instance answers: a release build only reads.

mod args;
#[cfg(test)]
mod tests;
pub(super) use args::DebugArgs;

use self::DebugArgs as Args;
use super::agent::Params;
use super::off;
use super::server::ControlError;
use super::shared_app;
use crate::control::server::cast;
use crate::core::Core;
use crate::mac::relocate::{MoveError, move_to};
use crate::mac::{ax, devtools, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::debug_gate;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::Duration;

fn display(
    core: &Entity<Core>,
    p: &DebugArgs<'_>,
    live: bool,
    cx: &mut AsyncApp,
) -> Result<DisplayId, ControlError> {
    super::agent::display(core, &p.as_args(), live, cx)
}

fn usable(
    core: &Entity<Core>,
    connection: u64,
    p: &DebugArgs<'_>,
    id: DisplayId,
    method: Option<agent_screen_mcp::protocol::ControlMethod>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    super::agent::usable(core, connection, &p.as_args(), id, method, cx)
}

/// `?` for `handle`, which answers `Option<Result>`: a missing required
/// parameter ends the call with its error.
macro_rules! required {
    ($param:expr) => {
        match $param {
            Ok(value) => value,
            Err(error) => return Some(Err(error)),
        }
    };
}

mod inspection;
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "control/debug/phone.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
mod phone;
mod surfaces;
mod windows_debug;

use inspection::{
    debug_autonomy, debug_card, debug_glow, debug_icon, debug_input_observer, debug_viewer,
    debug_viewer_input,
};
use surfaces::{debug_displays_arrange, debug_displays_state, debug_show};
#[cfg(debug_assertions)]
use windows_debug::debug_user_window;
use windows_debug::{
    debug_activated, debug_answer_help, debug_answer_window, debug_hand_over, debug_take_back,
    debug_transit, debug_user_click,
};

/// Test hooks: in debug builds, or with `AGENTSCREEN_DEBUG=1` for measuring a
/// release build.
pub(crate) fn enabled() -> bool {
    cfg!(debug_assertions) || env_debug()
}

fn env_debug() -> bool {
    std::env::var_os("AGENTSCREEN_DEBUG").is_some_and(|v| v == "1")
}

/// Handle a `debug*` control method when debug methods are enabled. Returns
/// `None` if debug methods are off or `method` is not a debug method.
pub(super) async fn handle(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    raw: &Params,
    cx: &mut AsyncApp,
) -> Option<Result<Value, ControlError>> {
    if !enabled() {
        return None;
    }
    let p = &DebugArgs::new(raw);
    let debug_build = cfg!(debug_assertions);
    let surface =
        (method == "debugShow").then(|| p.string("surface").unwrap_or_else(|| "viewer".into()));
    let surface = surface.as_deref();
    debug_gate::reach(method, surface)?;
    if !debug_gate::allowed(
        method,
        surface,
        debug_build,
        env_debug(),
        agent_screen_mcp::endpoint::instance().as_deref(),
    ) {
        return Some(Err(ControlError::invalid(debug_gate::refusal(
            method,
            surface,
            debug_build,
        ))));
    }
    // debugLocale, debugAppearance and debugSnapshot: the e2e instance's
    // visual snapshots, in debug builds only.
    #[cfg(debug_assertions)]
    if let Some(result) = super::debug_visual::handle(method, p, cx).await {
        return Some(result);
    }
    let result = match method {
        // Test hook: stands in for the user's input in the Viewer.
        "debugTakeover" => {
            let id = match display(core, p, false, cx) {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            let active = p.flag("active");
            core.update(cx, |c, cx| {
                if active {
                    c.take_over(id, cx)
                } else {
                    c.hand_back(id, cx)
                }
            });
            Ok(json!({}))
        }
        // Test hook: the user's input on a display in a Takeover (ADR 0027),
        // as the Viewer reports it: `signal` input notes it `agoMs` ago;
        // press and release note a press going down or up then. The
        // Viewer leaving or coming back goes through debugShow viewer and
        // collapse, the real path.
        "debugDoneSignal" => {
            let id = match display(core, p, false, cx) {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            let signal = required!(p.require_str("signal"));
            let now = std::time::Instant::now();
            let ago = Duration::from_millis(cast::ms(p.int("agoMs").unwrap_or(0)));
            let at = now.checked_sub(ago).unwrap_or(now);
            core.update(cx, |c, cx| {
                let d = &mut c.displays;
                match signal {
                    "input" => d.note_takeover_input(id, at),
                    "press" | "release" => d.note_takeover_press(id, at, signal == "press"),
                    _ => return Err(ControlError::invalid("signal is input, press or release")),
                }
                cx.notify();
                let current = d.done_signal(id, now);
                Ok(json!({
                    "current": current.map(|c| c.signal.tag()),
                    "signalId": current.map(|c| c.id),
                    "held": d.takeover_press_held(id),
                }))
            })
        }
        // Each floating panel's window and card, and whether WindowServer
        // draws its shadow (`Shell::debug_panels`).
        "debugPanels" => cx
            .update(|cx| {
                crate::ui::shell::current()
                    .and_then(|shell| shell.upgrade())
                    .map(|shell| shell.read(cx).debug_panels())
            })
            .ok_or_else(|| ControlError::failed("no UI")),
        // Move any window, by pid and id, to a global point: a test puts a
        // system alert on an agent display with it.
        "debugMoveWindow" => {
            let target = WindowTarget {
                pid: cast::pid(required!(p.require_int("pid"))),
                window_id: cast::id32(required!(p.require_int("windowId"))),
            };
            let (x, y) = (p.number("x").unwrap_or(0.0), p.number("y").unwrap_or(0.0));
            let moved = off(cx, move || {
                ax::window_element(target).is_some_and(|w| ax::set_position(&w, x, y))
            })
            .await;
            Ok(json!({ "moved": moved }))
        }
        "debugViewer" => debug_viewer(core, cx),
        "debugPassthrough" | "debugPassthroughEnd" => debug_passthrough(method, p, cx),
        "debugStreams" => {
            // Each display's capture stream: running, showing another
            // screen, frames delivered, restarts.
            let streams = cx.update(|cx| {
                crate::ui::stream::global()
                    .map(|streams| streams.read(cx).debug())
                    .unwrap_or_default()
            });
            Ok(json!({ "streams": streams }))
        }
        "debugWebPreview" => Ok(crate::web::debug_status()),
        // The latest display change's regather (#291): its generation and
        // whether it still runs, so a test can wait for it to settle.
        "debugRegather" => {
            let status = cx.update(|cx| {
                crate::ui::shell::current()
                    .and_then(|shell| shell.upgrade())
                    .map(|shell| shell.read(cx).regather_status())
            });
            let (generation, running) = status.unwrap_or((0, false));
            Ok(json!({ "generation": generation, "running": running }))
        }
        _ => return space_methods(core, connection, method, p, cx).await,
    };
    Some(result)
}

async fn space_methods(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<Result<Value, ControlError>> {
    let result = match method {
        // What a Space switch does (Native::SpaceChanged): move windows of
        // live Agent Displays off Spaces their display doesn't show.
        "debugSpaceChanged" => {
            let ran = cx.update(|cx| {
                crate::ui::shell::current()
                    .and_then(|shell| shell.upgrade())
                    .map(|shell| {
                        shell.update(cx, super::super::ui::shell::Shell::gather_stray_spaces);
                    })
                    .is_some()
            });
            Ok(json!({ "ran": ran }))
        }
        // Move any window to a Space by id, as the Space gather does, so a
        // test can strand a window on a Space no display shows.
        "debugMoveToSpace" => {
            let window = cast::id32(required!(p.require_int("windowId")));
            let space = cast::id64(required!(p.require_int("space")));
            let moved = off(cx, move || {
                crate::mac::cg::move_window_to_space(window, space)
            })
            .await;
            Ok(json!({ "moved": moved }))
        }
        // Each display's Spaces, as the Space gather reads them.
        "debugSpaces" => {
            let displays = off(cx, crate::mac::cg::display_spaces)
                .await
                .unwrap_or_default();
            Ok(json!({
                "displays": displays
                    .iter()
                    .map(|d| json!({
                        "uuid": d.uuid,
                        "current": d.current,
                        "userSpaces": d.user_spaces,
                    }))
                    .collect::<Vec<_>>()
            }))
        }
        // The Spaces holding a window, as the Space gather reads them.
        "debugWindowSpaces" => {
            let window = cast::id32(required!(p.require_int("windowId")));
            let spaces = off(cx, move || crate::mac::cg::window_spaces(window)).await;
            Ok(json!({ "spaces": spaces }))
        }
        "debugViewerInput" => debug_viewer_input(p, cx).await,
        // Test hook: the front app's focused window reads as unknown, as
        // when the app doesn't answer accessibility in time.
        "debugFocusUnknown" => {
            let on = p.bool("on").unwrap_or(true);
            shared_app::force_focus_unknown(on);
            Ok(json!({ "on": on }))
        }
        // Test hook: how long a call waits for an action the user's front
        // app blocks before it answers input_pending; 0 restores 30 s.
        "debugFrontWait" => {
            let ms = cast::ms(p.int("ms").unwrap_or(0));
            super::front_queue::set_wait_for_tests(ms);
            // The waiting line shows as soon as the call answers.
            core.update(cx, |c, cx| {
                c.input_queue.set_line_ms_for_tests(ms);
                cx.notify();
            });
            Ok(json!({ "ms": ms }))
        }
        // Test hook: how long a click aimed at a pop-up waits on the input
        // thread before its press, so a script can close the pop-up after
        // the click's first look (#348); 0 restores none.
        "debugPressDelay" => {
            let ms = cast::ms(p.int("ms").unwrap_or(0).clamp(0, 5000));
            crate::mac::input::set_press_delay_for_tests(ms);
            Ok(json!({ "ms": ms }))
        }
        // Test hook: what the last hold of the user's keys during a launch
        // did (#110): how many events and key downs, how long, and why it
        // ended. Counts only, never which keys.
        "debugKeyHold" => Ok(match crate::mac::key_hold::last() {
            Some(s) => json!({
                "events": s.events,
                "keyDowns": s.key_downs,
                "ms": s.ms,
                "end": format!("{:?}", s.end),
                "sent": s.sent,
                "discarded": s.discarded,
            }),
            None => json!({ "events": null }),
        }),
        // Test hook (#222): an app's AXManualAccessibility and
        // AXEnhancedUserInterface, with `on` set to turn the latter on or
        // off first; with `windowId`, each element of that window's page
        // with the actions it lists.
        "debugEnhancedUi" => {
            let pid = cast::pid(required!(p.require_int("pid")));
            let on = p.bool("on");
            let window = p.int("windowId").map(|w| WindowTarget {
                pid,
                window_id: cast::id32(w),
            });
            Ok(off(cx, move || {
                let answered = on.map(|on| ax::set_enhanced_ui(pid, on));
                let elements: Vec<Value> = window
                    .map(|w| ax::web_actions(w, 400))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(role, label, actions)| {
                        json!({ "role": role, "label": label, "actions": actions })
                    })
                    .collect();
                json!({
                    "answered": answered,
                    "manual": ax::app_flag(pid, "AXManualAccessibility"),
                    "enhanced": ax::app_flag(pid, "AXEnhancedUserInterface"),
                    "elements": elements,
                })
            })
            .await)
        }
        // Test hook: turn the check for a press's effect beside the user's
        // window off or on, to time what it costs.
        "debugPressCheck" => {
            let on = p.bool("on").unwrap_or(true);
            shared_app::set_press_check(on);
            Ok(json!({ "on": on }))
        }
        _ => return window_methods(core, connection, method, p, cx).await,
    };
    Some(result)
}

async fn window_methods(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<Result<Value, ControlError>> {
    let result = match method {
        // Test hook: the user hands a window over from the Give menu.
        "debugHandOver" => debug_hand_over(core, p, cx),
        // Test hook: the user answers the display's Window Request, as the
        // card's buttons do, once one is open.
        "debugAnswerWindow" => debug_answer_window(core, p, cx).await,
        // Test hook: the user answers the display's Help Request, as the
        // card's buttons or the notification's actions do. `answer` is
        // continue, reply (with `text`), later or takeOver; `via`
        // notification takes the notification's path, for the request
        // `requestId` when given, as a notification posted for it carries.
        "debugAnswerHelp" => debug_answer_help(core, p, cx),
        // Test hook: the user takes a window back from the Take Back menu.
        "debugTakeBack" => debug_take_back(core, p, cx).await,
        // Test hook: the session that holds the user stand-in stage gives
        // up a window it launched there, so the window counts as the user's
        // own, as on a real screen of theirs. The claim stays, so AeroSpace
        // leaves the window on the stage.
        #[cfg(debug_assertions)]
        "debugUserWindow" => debug_user_window(core, connection, p, cx).await,
        // Test hook: which agent the setup window says loaded the tools.
        "debugAgentReady" => {
            let Some(shell) = crate::ui::shell::current() else {
                return Some(Err(ControlError::failed("no UI")));
            };
            let agent = match shell
                .read_with(cx, |shell, _| shell.last_agent_ready())
                .map_err(|e| ControlError::failed(e.to_string()))
            {
                Ok(agent) => agent,
                Err(e) => return Some(Err(e)),
            };
            Ok(json!({ "agent": agent }))
        }
        // Test hook: only an Input Loan's focus step on `windowId`, which
        // takes the front app and gives it back, watched for `watchMs`.
        "debugLoanFocus" => {
            let Some(window) = p.int("windowId").and_then(|w| windows::find(cast::id32(w))) else {
                return Some(Err(ControlError::not_found("no window with that id")));
            };
            let target = window.target;
            let watch = Duration::from_millis(cast::ms(p.int("watchMs").unwrap_or(2000)));
            off(cx, move || {
                crate::mac::real_input::debug_forward(target, watch)
            })
            .await
            .map_err(ControlError::app_busy)
        }
        // Test hook: macOS last named `pid` the front app, as when the user
        // had just used it, without making it active.
        "debugFront" => {
            crate::mac::input::note_activation(p.int("pid").map(cast::pid));
            Ok(json!({}))
        }
        // Test hook: the user brought `pid` to the front, as from the Dock:
        // the displays the reminder of where its windows are named.
        // With `user`, the Transit Display's path instead (ADR 0031): true
        // as the user's Dock click, false as Agent Screen's own activation.
        // With `observed`, that path as the presses noted just before read
        // it, as `debugUserKey`'s typing.
        "debugActivated" => debug_activated(p, cx).await,
        // The e2e instance only: the Transit Display's setting, `on` to set
        // it as Settings' row does, and what waits there (ADR 0031).
        "debugTransit" => debug_transit(core, p, cx).await,
        // Test hooks for updates: check the feed now without a window, and
        // what is waiting to be installed.
        "debugCheckForUpdates" => {
            crate::mac::update::check_in_background();
            Ok(json!({ "available": crate::mac::update::available() }))
        }
        // Test hook: a made-up update of `version` is downloaded, as
        // Sparkle hands one over. Its install only counts, in
        // `debugUpdateState`'s `installs`; the app never restarts.
        "debugUpdateReady" => {
            let version = p.string("version").unwrap_or_else(|| "0.2.0".into());
            crate::mac::update::debug_ready(version);
            Ok(json!({}))
        }
        "debugUpdateState" => {
            let card = crate::ui::shell::current()
                .and_then(|shell| shell.read_with(cx, |shell, _| shell.debug_update()).ok())
                .unwrap_or(Value::Null);
            Ok(json!({
                "available": crate::mac::update::available(),
                "pending": crate::mac::update::pending(),
                // What Install and Relaunch in Sparkle's window reads.
                "agentDisplays": crate::mac::update::agents_using(),
                "installs": crate::mac::update::debug_installs(),
                "card": card,
                // Settings' channel and the feed Sparkle's next check reads.
                "channel": crate::mac::update::channel().as_str(),
                "feed": crate::mac::update::feed(),
                "version": agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
            }))
        }
        // Test hook: the user's left click at a global point, as the global
        // monitor reports it, such as on an app's Dock icon.
        "debugUserClick" => debug_user_click(p, cx).await,
        // Test hook: what Agent Screen would do now if the agents' browser
        // instance `pid` came to the front by another app, from the user's
        // latest input, without doing it (ADR 0022).
        "debugAgentsActivated" => {
            let pid = cast::pid(required!(p.require_int("pid")));
            let agents = devtools::is_agents(pid);
            let decided = off(cx, move || devtools::on_agents_activated(pid)).await;
            Ok(json!({ "agents": agents, "decision": format!("{decided:?}") }))
        }
        // Test hook: a DevTools command through Agent Screen's pipe to
        // `pid`, in the page `target` when given, for verifying a browser
        // (ADR 0022).
        "debugDevtools" => {
            let pid = cast::pid(required!(p.require_int("pid")));
            let method = required!(p.require_str("method")).to_string();
            let params = p.0.get("params").cloned().unwrap_or(json!({}));
            let target = p.string("target");
            off(cx, move || {
                let channel = devtools::channel(pid, Duration::from_secs(2))
                    .ok_or_else(|| format!("pid {pid} has no pipe"))?;
                channel.raw(&method, params, target.as_deref())
            })
            .await
            .map(|result| json!({ "result": result }))
            .map_err(ControlError::failed)
        }
        // Test hook: a key press of the user's that went to `pid`, as the
        // global key monitor reports one typed into Spotlight. Without
        // `pid`, one to whichever app is in front, as the monitor reports
        // the user's typing.
        "debugUserKey" => {
            match p.int("pid") {
                Some(pid) => {
                    let pid = cast::pid(pid);
                    off(cx, move || crate::mac::catch::user_key_to(pid)).await;
                }
                None => off(cx, crate::mac::catch::user_pressed_key).await,
            }
            Ok(json!({}))
        }
        _ => return app_methods(core, connection, method, p, cx).await,
    };
    Some(result)
}

async fn app_methods(
    core: &Entity<Core>,
    connection: u64,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<Result<Value, ControlError>> {
    let result = match method {
        // A panic on the main thread after the reply, as one in an AppKit
        // callback: the app aborts.
        "debugPanic" => {
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                #[expect(
                    clippy::panic,
                    reason = "debugPanic intentionally panics to exercise crash reporting"
                )]
                {
                    panic!("debugPanic");
                }
            })
            .detach();
            Ok(json!({}))
        }
        "debugQuit" => {
            // Quits the way the menu does, after this reply goes out.
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                cx.update(|cx| cx.quit());
            })
            .detach();
            Ok(json!({}))
        }
        // Test hook: Move to Applications from `from` into the folder `to`,
        // as the banner's button runs it, without opening the copy. The
        // e2e instance only, and never into an Applications folder.
        "debugMoveApp" => {
            let from = std::path::PathBuf::from(required!(p.require_str("from")));
            let to = std::path::PathBuf::from(required!(p.require_str("to")));
            let replace = p.0.get("replace").and_then(Value::as_bool).unwrap_or(false);
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let applications = to.starts_with("/Applications")
                || home.is_some_and(|h| to.starts_with(h.join("Applications")));
            if applications || !to.is_absolute() || !from.is_absolute() {
                return Some(Err(ControlError::invalid(
                    "debugMoveApp needs absolute paths outside Applications",
                )));
            }
            Ok(match off(cx, move || move_to(&from, &to, replace)).await {
                Ok(dest) => json!({ "moved": dest.display().to_string() }),
                Err(MoveError::Exists(dest)) => json!({ "exists": dest.display().to_string() }),
                Err(MoveError::Failed(error)) => json!({ "error": error }),
            })
        }
        // Test hook: Reset Permissions' helper for `bundleId` and
        // `bundlePath`, waiting for `pid`, with the stand-ins the e2e
        // instance names in AGENTSCREEN_TCCUTIL and AGENTSCREEN_OPEN. The
        // app doesn't quit. Refused without both stand-ins.
        "debugResetHelper" => {
            use crate::mac::permissions::{reset_commands, reset_tools, spawn_reset};
            let stand_ins = std::env::var_os("AGENTSCREEN_TCCUTIL").is_some()
                && std::env::var_os("AGENTSCREEN_OPEN").is_some();
            if !stand_ins {
                return Some(Err(ControlError::invalid(
                    "debugResetHelper needs AGENTSCREEN_TCCUTIL and AGENTSCREEN_OPEN",
                )));
            }
            let id = required!(p.require_str("bundleId"));
            let bundle = std::path::PathBuf::from(required!(p.require_str("bundlePath")));
            let pid = cast::id32(required!(p.require_int("pid")));
            reset_tools()
                .and_then(|tools| {
                    reset_commands(id, &bundle, pid, &tools).map_err(|e| e.to_string())
                })
                .and_then(|script| spawn_reset(&script).map(|()| script.steps))
                .map(|steps| json!({ "steps": steps }))
                .map_err(ControlError::invalid)
        }
        "debugInputObserver" => debug_input_observer(p, cx),
        // The Help Card's width and its buttons' bounds at the last paint.
        "debugCard" => Ok(debug_card(cx)),
        // Which picture the menu bar icon shows: idle, working, asking or setup.
        "debugIcon" => debug_icon(cx),
        // The Displays window's snapshot: every display's class, the
        // tiles it draws and the diagnosis, in English, with the window's
        // own lines while it is open. Read fresh while it is closed.
        "debugDisplaysState" => debug_displays_state(cx).await,
        "debugDisplaysArrange" => debug_displays_arrange(p, cx),
        "debugShow" => debug_show(core, connection, p, cx).await,
        "debugGlow" => debug_glow(p, cx).await,
        // The e2e instance only: it shows the user's activity, Kept
        // Windows and agent clients.
        "debugAutonomy" => Ok(debug_autonomy(core, p, cx)),
        // The e2e instance only: a release build with debug methods on the
        // default instance can't fake the user's idle time.
        "debugActivity" => {
            crate::mac::activity::set_override(p.0);
            Ok(json!({ "override": crate::mac::activity::overridden() }))
        }
        // The e2e instance only: Window Turn's idle line, shortened for a
        // script, failures for the mover's next moves (`failMoves`, 0 to
        // 10), and every window's turn, visit and line (ADR 0030).
        "debugTurn" => {
            let idle = p.int("idleMs").map(cast::ms);
            if let Some(n) = p.int("failMoves") {
                crate::control::turn::fail_moves(u32::try_from(n.clamp(0, 10)).unwrap_or(0));
            }
            Ok(core.update(cx, |c, _| {
                if let Some(ms) = idle {
                    c.displays.turns.idle_ms = ms;
                }
                let slots: Vec<Value> = c
                    .displays
                    .turns
                    .slots()
                    .map(|(w, s)| {
                        json!({
                            "windowId": w,
                            "holder": s.holder,
                            "turn": s.turn.as_str(),
                            "from": s.away.as_ref().map(|a| a.from),
                            "waiters": s.waiters.iter().map(|w| w.display).collect::<Vec<_>>(),
                            "moving": s.moving,
                        })
                    })
                    .collect();
                json!({ "idleMs": c.displays.turns.idle(), "slots": slots })
            }))
        }
        _ => return phone::handle(core, method, p, cx).await,
    };
    Some(result)
}

/// Viewer Passthrough (ADR 0029). `debugPassthrough`: its state and
/// measures; `action` `reset` starts the measures anew.
/// `debugPassthroughEnd`: `why` ends it as a lock, an Input Grant, a
/// Keyboard Borrow or a collapse would, or `resize` with `width` and
/// `height` sizes the Viewer, keeping its top-left corner.
fn debug_passthrough(method: &str, p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    use crate::mac::passthrough;
    if method == "debugPassthrough" {
        let action = p.string("action");
        return Ok(passthrough::debug(action.as_deref()));
    }
    if p.string("action").as_deref() == Some("resize") {
        let width = p.number("width").unwrap_or(900.0);
        let height = p.number("height").unwrap_or(600.0);
        cx.update(|_| passthrough::debug_resize(width, height))
            .map_err(ControlError::failed)?;
    } else {
        let why = p.string("why").unwrap_or_else(|| "lock".into());
        passthrough::end(&why).map_err(ControlError::invalid)?;
    }
    Ok(passthrough::debug(None))
}
