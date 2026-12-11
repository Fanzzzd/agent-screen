//! Requests windows and opens targets in running apps.

use super::plan::{PageWindow, new_window_in};
use super::watch::{ASKED_WINDOW_WAIT, LATE_WINDOW_WAIT};
use super::{AgentsInstance, Start};
use super::{Launched, already_running, hold_launch_for_tests, open_in_background, shows_url};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, ax, cg, devtools, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

/// The same, counted from when `open` returns: it returns once the app has
/// the file.
const OPENED_WINDOW_WAIT: Duration = Duration::from_millis(2000);
/// However long `open` takes, a running app's turn ends this long after
/// Agent Screen's request.
const RUNNING_APP_TURN: Duration = Duration::from_millis(4000);

/// RUNNING_APP_TURN, or in test builds AGENTSCREEN_RUNNING_TURN_MS, which
/// sends every file down the path of one that opens late.
fn running_app_turn() -> Duration {
    std::env::var("AGENTSCREEN_RUNNING_TURN_MS")
        .ok()
        .filter(|_| crate::control::debug::enabled())
        .and_then(|ms| ms.parse().ok())
        .map_or(RUNNING_APP_TURN, Duration::from_millis)
}

pub(in crate::control::agent) async fn start_key_hold(
    user: WindowTarget,
    cx: &mut AsyncApp,
) -> Option<crate::mac::key_hold::Hold> {
    off(cx, move || {
        crate::mac::input::is_front(user.pid)
            .then(|| crate::mac::key_hold::start(user))
            .flatten()
    })
    .await
}

pub(in crate::control::agent) async fn finish_key_hold(
    hold: &mut Option<crate::mac::key_hold::Hold>,
    end: agent_screen_model::key_hold::End,
    cx: &mut AsyncApp,
) {
    if let Some(id) = hold.take().map(|h| h.detach()) {
        off(cx, move || crate::mac::key_hold::finish(id, end)).await;
    }
}

pub(in crate::control::agent) async fn unclaim_and_already_running(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    name: &str,
    instances_before: &[i32],
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    core.update(cx, |c, _| {
        if let Some(d) = c.displays.get_mut(id) {
            d.started.remove(&pid);
        }
    });
    already_running(core, id, name, instances_before, cx).await
}

/// Start a Chromium or Electron app with a private DevTools pipe (ADR 0010,
/// ADR 0022). Returns the spawned pid, whether it starts with no window,
/// and a one-shot outcome channel on success; `None` falls back to
/// `open_in_background`.
pub(in crate::control::agent) async fn spawn_piped_browser(
    core: &Entity<Core>,
    name: &str,
    path: &std::path::Path,
    bounds: Rect,
    first: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Option<(i32, bool, std::sync::mpsc::Receiver<bool>)> {
    let path = path.to_path_buf();
    // A browser opens its windows on the display, never on the user's
    // screen first (#123).
    let browser = off(cx, {
        let path = path.clone();
        move || app::handles_web(&path)
    })
    .await;
    // Started while a spare display is being made, it would lose
    // that place: let the spare come first, up to 2 s.
    for _ in 0..100 {
        if !browser || !core.read_with(cx, |c, _| c.making_spare()) {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    let mut arguments = if browser {
        agent_screen_model::launch::browser_window_switches(bounds)
    } else {
        Vec::new()
    };
    arguments.extend(start.open_arguments());
    // The agents' instance shows no window as it starts: Chromium shows
    // its startup window with activation, which takes the user's front
    // app. Its first window comes through the pipe, which opens windows
    // without activating it (ADR 0022). A browser that keeps its pages
    // in windows of its own, as Dia, opens its startup window without
    // activation and makes none through the pipe.
    let through_pipe = start.agents_start && {
        let path = path.clone();
        off(cx, move || {
            app::bundle_id_at(&path)
                .is_none_or(|id| agent_screen_model::agent_browser::pipe_makes_windows(&id))
        })
        .await
    };
    let first_page = if through_pipe {
        arguments.push(agent_screen_model::agent_browser::NO_STARTUP_WINDOW.into());
        Some(first.unwrap_or("about:blank").to_string())
    } else {
        arguments.extend(first.map(String::from));
        None
    };
    let environment = start.environment.clone();
    let started = off(cx, move || {
        hold_launch_for_tests();
        devtools::spawn(&path, &arguments, &environment)
    })
    .await;
    match started {
        Ok(pid) => {
            if start.agents_start
                && let Some(profile) = start
                    .arguments
                    .iter()
                    .find(|a| a.starts_with("--user-data-dir="))
            {
                devtools::mark_agents(pid, profile);
            }
            if let Some(url) = first_page {
                let margin = agent_screen_model::launch::WINDOW_MARGIN;
                let frame = bounds.inset(margin, margin);
                cx.background_executor()
                    .spawn(async move {
                        let made = devtools::channel(pid, Duration::from_secs(15))
                            .ok_or_else(|| "no pipe within 15 s".to_string())
                            .and_then(|c| {
                                // Its launch must be over before its first
                                // window shows, or Chromium brings that
                                // window to the front (#241).
                                app::finish_launch(pid);
                                c.new_window(&url, frame)
                            });
                        log::info!(
                            "launch: the agents' instance {pid}'s first window through its pipe: {made:?}"
                        );
                    })
                    .detach();
            }
            let (done, outcome) = std::sync::mpsc::channel();
            let _ = done.send(true);
            Some((pid, through_pipe, outcome))
        }
        Err(e) => {
            log::warn!("launch: couldn't start {name} with a pipe ({e}); opening it");
            None
        }
    }
}

pub(in crate::control::agent) enum RunningWindowStop {
    Failed(ControlError),
    Missing(&'static str),
}

/// The window this display holds that a running app's URL may open in,
/// when the app has no window outside the display's records (#309).
pub(in crate::control::agent) async fn held_url_window(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    cx: &mut AsyncApp,
) -> Option<windows::Window> {
    let held = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| d.records.keys().copied().collect())
            .unwrap_or_default()
    });
    off(cx, move || {
        let app_windows: Vec<_> = cg::windows_of(pid)
            .into_iter()
            .filter(|w| w.layer == 0 && w.bounds.width > 40.0 && w.bounds.height > 40.0)
            .map(|w| w.target.window_id)
            .collect();
        if !agent_screen_model::launch::url_into_held_window(&app_windows, &held) {
            return None;
        }
        windows::on_display(id)
            .into_iter()
            .find(|w| w.target.pid == pid && w.layer == 0 && held.contains(&w.target.window_id))
    })
    .await
}

/// Ask a running app for a new window: through the agents' instance pipe
/// (ADR 0022), or through the app's New Window menu item with retries for an
/// app that just started.
#[expect(
    clippy::too_many_arguments,
    reason = "running-app window request threads display, session, app metadata, and launch args"
)]
pub(super) async fn request_running_window(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    name: &str,
    bounds: Rect,
    target: Option<&str>,
    is_url: bool,
    agents: Option<&AgentsInstance>,
    catch_pause: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    cx: &mut AsyncApp,
) -> Result<Option<(String, PageWindow)>, RunningWindowStop> {
    // An app that has just started may not have its menus yet.
    let mut asked = ax::NewWindow::NotReady;
    let mut pipe_page = None;
    // The agents' instance gets its window, and the URL in it, through
    // its pipe, never through its menus or LaunchServices (ADR 0022).
    if let Some(agents) = agents.cloned() {
        let url = target.filter(|_| is_url).map(String::from);
        let url_for_page = url.clone();
        let opened = {
            let agents = agents.clone();
            off(cx, move || new_window_in(&agents, url.as_deref(), bounds)).await
        };
        let failed = match opened {
            Ok((_, PageWindow::Frameless)) => {
                // Into the agents' window on this display, through the
                // page it shows.
                let (only, url) = (agents.pid, url_for_page.clone());
                let into = off(cx, move || {
                    let window = windows::on_display(id)
                        .into_iter()
                        .find(|w| w.target.pid == only && w.layer == 0)
                        .ok_or("keeps its pages in its own windows, which its pipe can't open, and has no window on this display; call launch_app again once its window is here".to_string())?;
                    if let Some(url) = url {
                        devtools::channel(only, Duration::from_secs(1))
                            .ok_or("doesn't answer on its pipe".to_string())?
                            .navigate_visible_page(bounds, &url)
                            .map_err(|e| format!("couldn't open the page in its window on this display: {e}"))?;
                    }
                    Ok::<_, String>(window.target.window_id)
                })
                .await;
                match into {
                    Ok(_) => {
                        asked = ax::NewWindow::Pressed;
                        pipe_page = Some((String::new(), PageWindow::Frameless));
                        None
                    }
                    Err(e) => Some(e),
                }
            }
            Ok(page) => {
                asked = ax::NewWindow::Pressed;
                pipe_page = Some(page);
                None
            }
            Err(e) => Some(e),
        };
        if let Some(e) = failed {
            return Err(RunningWindowStop::Failed(ControlError::failed(format!(
                "the agents' {name} {e}"
            ))));
        }
    }
    for _ in 0..10 {
        if agents.is_some() {
            break;
        }
        let pause = catch_pause.clone();
        asked = cx
            .background_executor()
            .spawn(async move {
                let asked = ax::press_new_window_with(pid, || {
                    if let Some(p) = pause.as_ref() {
                        p.store(false, std::sync::atomic::Ordering::Release);
                    }
                });
                if asked != ax::NewWindow::Pressed
                    && let Some(p) = pause.as_ref()
                {
                    p.store(true, std::sync::atomic::Ordering::Release);
                }
                asked
            })
            .await;
        if asked != ax::NewWindow::NotReady {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(150))
            .await;
    }
    // Just started and no window yet: its menus may not have the item
    // yet. Give them up to 3 s.
    let just_started = || {
        off(cx, move || {
            app::launched_within(pid, LATE_WINDOW_WAIT)
                && !windows::all()
                    .iter()
                    .any(|w| w.target.pid == pid && w.layer == 0)
        })
    };
    // Only this display's own launch has a watch that moves the window.
    let started_here = core.read_with(cx, |c, _| {
        c.displays.get(id).is_some_and(|d| d.started.contains(&pid))
    });
    // This display's own launch answers at once: its watch moves the
    // window when it comes.
    if asked == ax::NewWindow::Missing && !started_here && just_started().await {
        for _ in 0..20 {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let pause = catch_pause.clone();
            asked = cx
                .background_executor()
                .spawn(async move {
                    let asked = ax::press_new_window_with(pid, || {
                        if let Some(p) = pause.as_ref() {
                            p.store(false, std::sync::atomic::Ordering::Release);
                        }
                    });
                    if asked != ax::NewWindow::Pressed
                        && let Some(p) = pause.as_ref()
                    {
                        p.store(true, std::sync::atomic::Ordering::Release);
                    }
                    asked
                })
                .await;
            if asked != ax::NewWindow::Missing {
                break;
            }
        }
    }
    let starting = asked == ax::NewWindow::Missing && just_started().await;
    let missing = match asked {
        ax::NewWindow::Pressed => None,
        ax::NewWindow::Disabled => Some("app_busy"),
        // The first launch's watch moves its window when it comes.
        ax::NewWindow::Missing if started_here && starting => Some("still_starting"),
        // Started by the user or another session moments ago.
        ax::NewWindow::Missing if starting => Some("just_started"),
        ax::NewWindow::Missing => Some("no_new_window"),
        ax::NewWindow::NotReady => Some("menus_unreadable"),
    };
    // A locked screen or a stuck lock-screen shield hides every window and
    // menu from Accessibility, which reads as a busy or starting app (#423).
    if missing.is_some()
        && let Some(why) = off(cx, ax::lock_shield_error_message).await
    {
        return Err(RunningWindowStop::Failed(ControlError::failed(format!(
            "could not open a new window of {name}: {why}"
        ))));
    }
    match missing {
        Some(reason) => Err(RunningWindowStop::Missing(reason)),
        None => Ok(pipe_page),
    }
}

/// Note that display `id` is launching the running app `pid`, before the
/// window the launch opens, a new one or a document's, shows on the
/// user's screen: another display's catch or cold-start watch that sees it
/// there leaves it to this launch (`new_window::another_may_have_made`).
/// The mark holds until the launch, with its watch for a late document,
/// ends and drops the guard, at most `new_window::LAUNCH_MARK_MAX` from
/// the launch call or the watch's start.
pub(in crate::control::agent) fn note_launching(
    id: DisplayId,
    pid: i32,
) -> crate::mac::catch::Launching {
    crate::mac::catch::launching(id, pid)
}

/// Send a URL to a running app's newly opened window before placing it,
/// trying its address field first and falling back to `open_in_background`.
pub(in crate::control::agent) async fn open_url_in_new_window(
    new_window: WindowTarget,
    path: &std::path::Path,
    target: Option<&str>,
    was_running: bool,
    is_url: bool,
    uses_agents_instance: bool,
    cx: &mut AsyncApp,
) -> Option<bool> {
    match (was_running && is_url && !uses_agents_instance)
        .then_some(target)
        .flatten()
    {
        // The agents' instance opened the URL in the window itself.
        None if uses_agents_instance && is_url => Some(true),
        Some(target) => {
            // Into the new window's address field where there is
            // one Agent Screen knows; else the system sends the URL.
            let url = target.to_string();
            let in_field = cx
                .background_executor()
                .spawn(async move { ax::open_in_address_field(new_window, &url) })
                .await;
            log::debug!("launch: URL through the address field: {in_field}");
            Some(
                in_field
                    || match open_in_background(
                        path.to_path_buf(),
                        Some(target.to_string()),
                        false,
                        &Start::default(),
                        cx,
                    )
                    .await
                    {
                        Some(outcome) => {
                            cx.background_executor()
                                .spawn(async move {
                                    outcome
                                        .recv_timeout(Duration::from_secs(10))
                                        .unwrap_or(false)
                                })
                                .await
                        }
                        None => false,
                    },
            )
        }
        None => None,
    }
}

/// Watch for the URL to show in `window`, then hand key focus back to the
/// user's window and release any held keys (#110).
pub(in crate::control::agent) fn spawn_url_handback(
    window: WindowTarget,
    url: String,
    detected: Instant,
    hold: Option<crate::mac::key_hold::Hold>,
    user_window: Option<WindowTarget>,
    cx: &mut AsyncApp,
) -> gpui::Task<bool> {
    let held = hold.map(|h| h.detach());
    cx.background_executor().spawn(async move {
        let shown = shows_url(window, &url, detected);
        // The hold makes the user's window key, then sends
        // on what it held. Without one going on, focus goes
        // back here.
        let ran = held.is_some_and(|id| {
            crate::mac::key_hold::finish(id, agent_screen_model::key_hold::End::HandedBack)
        });
        if !ran
            && let Some(user) = user_window
            && crate::mac::input::is_front(user.pid)
            && ax::focused_window_id(user.pid) == Some(window.window_id)
        {
            let given = ax::make_main(user);
            log::debug!("launch: key focus back to the user's window: {given}");
        }
        shown
    })
}

/// Whether a window shows a file, by its AXDocument URL.
pub(in crate::control::agent) fn shows_document(
    target: WindowTarget,
    path: &std::path::Path,
) -> bool {
    ax::window_element(target)
        .and_then(|w| ax::document_path(&w))
        .is_some_and(|p| p == path)
}

/// Whether a running app has had its time to make the window Agent Screen
/// asked for: counted from Command-N, or from when `open` returned, and
/// never longer than RUNNING_APP_TURN from the request.
pub(in crate::control::agent) fn waited_long_enough(
    asked_for_window: bool,
    asked_at: Instant,
    requested_at: Instant,
    opened_at: Option<Instant>,
) -> bool {
    if asked_for_window {
        asked_at.elapsed() > ASKED_WINDOW_WAIT
    } else {
        requested_at.elapsed() > running_app_turn()
            || opened_at.is_some_and(|at| at.elapsed() > OPENED_WINDOW_WAIT)
    }
}
