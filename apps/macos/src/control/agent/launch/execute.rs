//! Starts or finds the target process and arms its window catch.

use super::{LaunchAttempt, Start};

use super::open_window::open_window;
use super::running::{note_launching, spawn_piped_browser, unclaim_and_already_running};
use super::watch::LATE_WINDOW_WAIT;
use super::{Launched, already_running, open_in_background, user_key_window};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, ax, cg, devtools};
use crate::model::{DisplayId, WindowTarget};
use gpui::{AsyncApp, Entity};
use objc2::MainThreadMarker;
use std::time::{Duration, Instant};

pub(super) struct OpenOutcome {
    opening: Option<std::sync::mpsc::Receiver<bool>>,
    pub(super) finished: Option<(bool, Instant)>,
}

impl OpenOutcome {
    pub(super) fn failed(&mut self) -> bool {
        if self.finished.is_none()
            && let Some(Ok(ok)) = self.opening.as_ref().map(|o| o.try_recv())
        {
            self.finished = Some((ok, Instant::now()));
        }
        matches!(self.finished, Some((false, _)))
    }
}

pub(super) struct ProcessOrigin {
    path: std::path::PathBuf,
    spawned: Option<i32>,
    only: Option<i32>,
}

impl ProcessOrigin {
    pub(super) fn quit_check(&self, pid: i32) -> impl FnOnce() -> bool + 'static {
        let path = self.path.clone();
        let Self { spawned, only, .. } = *self;
        move || {
            let here = spawned == Some(pid);
            let alive =
                !here && only.is_none_or(|o| o == pid) && app::is_bundle_pid_running(pid, &path);
            agent_screen_model::launch::has_quit(
                here,
                here && unsafe { libc::kill(pid, 0) } == 0,
                alive,
            )
        }
    }
}

pub(super) async fn launch_now(
    core: &Entity<Core>,
    id: DisplayId,
    name: &str,
    path: &std::path::Path,
    target: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let path = path.to_path_buf();
    let agents = start.agents.clone();
    let started = Instant::now();
    // Windows already on screen, or claimed by any display, aren't new.
    let mut before: std::collections::HashSet<u32> = off(cx, || {
        cg::on_screen_ids_where(|_, layer, bounds| {
            (0..=8).contains(&layer) && bounds.width > 40.0 && bounds.height > 40.0
        })
        .into_iter()
        .collect()
    })
    .await;
    before.extend(core.read_with(cx, |c, _| {
        c.displays
            .list
            .iter()
            .flat_map(|d| d.records.keys().copied())
            .collect::<Vec<_>>()
    }));
    // Every window then, minimized, hidden and on other Spaces too, as the
    // app's own list names them: a busy app's undescribed window is a new
    // one (#270), never the user's minimized one.
    let mut all_before = off(cx, cg::all_ids).await;
    all_before.extend(before.iter().copied());
    // A new instance is a starting app, whatever else runs from the bundle.
    let fresh = start.new_instance();
    // The agents' instance of a browser the user runs is the only one this
    // launch may use (ADR 0022).
    // place_window's reopen goes to the one process it found, never another
    // instance of the bundle.
    let only = agents.as_ref().map(|a| a.pid).or(start.reopen_pid);
    let process_watch =
        std::sync::Arc::new(std::sync::Mutex::new(app::ProcessWatch::new(&path, only)));
    let poll_pids = {
        let watch = std::sync::Arc::clone(&process_watch);
        move || {
            watch
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .poll_running_pids()
        }
    };
    let instances_before = off(cx, poll_pids.clone()).await;
    let was_running = !fresh && !instances_before.is_empty();
    // The process place_window would reopen quit meanwhile: starting the
    // app again would be a cold start nobody asked for.
    if start.reopen_pid.is_some() && !was_running {
        log::info!(
            "launch: pid {:?} to reopen is gone; not starting it again",
            start.reopen_pid
        );
        return Ok(Launched {
            window: None,
            was_running: false,
            reason: Some("reopen_failed"),
            pid: None,
            shared: false,
            turns: None,
            windows_on: Vec::new(),
        });
    }
    // New windows go straight onto the display, before the user sees them
    // or AeroSpace files them in the user's workspace.
    let bounds = cg::display_bounds(id);
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    // A starting app opens the URL or file in its first window. A running
    // one opens a file in a window of its own, but a URL as a tab of its
    // front window, which may be the user's. Ask for a new window first.
    // If it can't open one, send the URL only when this display holds
    // all of the app's windows.
    let is_url = target.is_some_and(|t| !t.starts_with('/'));
    // A running app opens no window on launch; ask it for a new one through
    // the menu item that opens one. Without such an item, as in Calculator
    // or Notes, there is none to give: say so now.
    let asked_for_window = was_running && (target.is_none() || is_url);
    // A running app may be the user's: take only the window Agent Screen
    // opens, and stay paused until `request_running_window` confirms an
    // enabled New Window menu item so an unrelated user window opened during
    // menu inspection is never grabbed (#413). A starting app's windows are
    // all Agent Screen's.
    let limit = was_running.then_some(1);
    let start_paused = asked_for_window && agents.is_none();
    let catch_from = |pid: i32| {
        let screen = screen.clone();
        async move {
            if start_paused {
                crate::mac::catch::Catch::start_paused(pid, id, screen, limit).await
            } else {
                crate::mac::catch::Catch::start(pid, id, screen, limit).await
            }
        }
    };
    let running = instances_before.first().copied();
    // The agents' running instance is shared by every session: its window
    // is the one its pipe made for this page, found below, and a catch
    // could take another session's window first.
    let mut catch = match running.filter(|_| !fresh && agents.is_none()) {
        Some(pid) => catch_from(pid).await,
        None => None,
    };

    // A running app given a file: its window is the one that shows the
    // file, whenever it comes, and never one the user opens meanwhile.
    let document = target
        .filter(|t| was_running && t.starts_with('/'))
        .and_then(|t| std::fs::canonicalize(t).ok());
    let first = (!was_running || !is_url)
        .then(|| target.map(String::from))
        .flatten();
    // Opening a running app with nothing to open only reopens it, and
    // TextEdit and others answer a reopen with a window of their own, on
    // the user's screen, besides the one Command-N asks for below.
    let could_not_open = || ControlError::failed(format!("could not open {name}"));
    let requested_at = Instant::now();
    // The new window may take the app's key focus from the user's window
    // before Agent Screen sees it: note theirs now, to hand it back after.
    let mut user_window = None;
    // A running app asked for a window may activate itself as it shows it,
    // as Finder does: the user's front app gets the front back while the
    // launch runs and a moment after (`mac::launch_front`).
    let _front_guard = running
        .filter(|_| !fresh)
        .map(crate::mac::launch_front::guard);
    if let Some(pid) = running.filter(|_| !fresh) {
        core.update(cx, |c, _| c.forwarder(id))
            .remember_user_window(pid)
            .await;
        user_window = off(cx, move || user_key_window(pid)).await;
    }
    // A Chromium or Electron app that starts here gets a private DevTools
    // pipe, so drags in its pages work (ADR 0010). `open` can't hand it
    // one: Agent Screen starts it. Only a browser takes a URL or file as
    // an argument; another app given one starts through `open`, without.
    let piped = !was_running
        && off(cx, {
            let (path, given) = (path.clone(), first.is_some());
            move || devtools::is_chromium(&path) && (!given || app::handles_web(&path))
        })
        .await;
    let mut spawned = None;
    // The agents' instance starts with no window, and its first comes
    // through its pipe at the display's frame (ADR 0022).
    let mut windowless = false;
    let opening = if piped {
        spawn_piped_browser(core, name, &path, bounds, first.as_deref(), start, cx)
            .await
            .map(|(pid, through_pipe, outcome)| {
                spawned = Some(pid);
                windowless = through_pipe;
                outcome
            })
    } else {
        None
    };
    // The running app's document window opens on the user's screen too.
    // The mark lasts until this launch returns.
    let launching = running
        .filter(|_| !fresh && document.is_some())
        .map(|pid| note_launching(id, pid));
    let opening = match opening {
        Some(o) => Some(o),
        None if !was_running || first.is_some() => Some(
            open_in_background(path.clone(), first, !was_running, start, cx)
                .await
                .ok_or_else(could_not_open)?,
        ),
        None => None,
    };
    // How `open` ended: None while it runs, or without one.
    let mut outcome = OpenOutcome {
        opening,
        finished: None,
    };
    let mut pid = None;
    // A new process of the bundle may be another tool's, started from a
    // shell meanwhile (issue #35): the new instance is the one launchd
    // started with these arguments. One that restarted itself under
    // another pid matches neither, so the first new one is it after all.
    let asked = start.open_arguments();
    let mut other = None;
    // A new instance of an app that already runs may be one that allows
    // only one: it hands its launch to the running instance and quits.
    let single_instance_risk = fresh && !instances_before.is_empty();
    let process_origin = ProcessOrigin {
        path: path.clone(),
        spawned,
        only,
    };
    for _ in 0..200 {
        // Started here: its pid is known.
        if spawned.is_some() {
            pid = spawned;
            break;
        }
        let now = off(cx, poll_pids.clone()).await;
        pid = if fresh {
            let new: Vec<i32> = now
                .into_iter()
                .filter(|p| !instances_before.contains(p))
                .collect();
            other = other.or(new.first().copied());
            let asked = asked.clone();
            off(cx, move || {
                new.into_iter().find(|&p| {
                    let parent = app::parent_pid(p).unwrap_or(0);
                    let argv = app::arguments(p).unwrap_or_default();
                    agent_screen_model::launch::is_opened(parent, &argv, &asked)
                })
            })
            .await
        } else {
            now.into_iter().next()
        };
        if pid.is_some() {
            break;
        }
        if outcome.failed() {
            return Err(could_not_open());
        }
        // `open` came back and no new process runs: an app that allows one
        // instance passed the launch to the running one and quit (#29).
        if single_instance_risk
            && other.is_none()
            && matches!(outcome.finished, Some((true, at)) if at.elapsed() > Duration::from_millis(500))
        {
            return already_running(core, id, name, &instances_before, cx).await;
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    if pid.is_none() && other.is_some() {
        log::info!("launch: no new instance of {name} matched its launch; taking {other:?}");
    }
    let Some(pid) = pid.or(other) else {
        // Name a locked screen or a stuck lock-screen shield, which can
        // keep the launch from finishing (#423).
        return Err(ControlError::failed(
            match off(cx, ax::lock_shield_error_message).await {
                Some(why) => format!("{name} did not start: {why}"),
                None => format!("{name} did not start"),
            },
        ));
    };
    if single_instance_risk && off(cx, process_origin.quit_check(pid)).await {
        return already_running(core, id, name, &instances_before, cx).await;
    }
    // Two sessions launching an app at once both see it start; it's the
    // first one's. Its cold start counts from here.
    let launched_at = Instant::now();
    if !was_running {
        // The agents' instance is every session's: no display holds it,
        // keeps a catch on it, or hands it to the session's next display.
        let ours = start.agents_start
            || core.update(cx, |c, _| {
                let claimed = c.displays.list.iter().any(|d| d.started.contains(&pid));
                !claimed
                    && c.displays
                        .get_mut(id)
                        .is_some_and(|d| d.started.insert(pid))
            });
        // Its windows are the agent's for 30 s from now unless the user
        // acts on it, whenever launch_app answers.
        if ours {
            crate::mac::catch::agent_acted_for(id, pid, LATE_WINDOW_WAIT);
        }
    }
    // A starting app takes accessibility observers only once it has set
    // up; until then, try again, and move any window that beats it.
    for _ in 0..100 {
        if catch.is_some() || single_instance_risk && off(cx, process_origin.quit_check(pid)).await
        {
            break;
        }
        catch = catch_from(pid).await;
        let seen = before.clone();
        // `open -j` starts an app hidden; one Agent Screen started itself
        // is hidden as soon as it can be, so its first window doesn't
        // draw on the user's screen.
        let hide = spawned.is_some() && !windowless;
        cx.background_executor()
            .spawn(async move {
                if hide && !app::is_hidden(pid) {
                    app::hide(pid);
                }
                // Never grab an arbitrary on-screen window of an already-running
                // app before `request_running_window` asks it for a new window (#413).
                if !asked_for_window {
                    for window_id in cg::on_screen_ids_where(|p, layer, bounds| {
                        p == pid && layer == 0 && bounds.width > 40.0 && bounds.height > 40.0
                    }) {
                        if !seen.contains(&window_id) {
                            let _ = ax::move_into(WindowTarget { pid, window_id }, bounds);
                        }
                    }
                }
            })
            .await;
        if catch.is_none() {
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
    }
    log::debug!(
        "launch: {name} is pid {pid} at {} ms, catching new windows: {}",
        started.elapsed().as_millis(),
        catch.is_some()
    );
    if single_instance_risk && off(cx, process_origin.quit_check(pid)).await {
        return unclaim_and_already_running(core, id, pid, name, &instances_before, cx).await;
    }
    // Started hidden: once its windows sit on the display, show them there.
    if !was_running && !windowless {
        for _ in 0..150 {
            // Browsers show themselves as they start, which draws their
            // first window on the user's screen: hide them again until it
            // sits on the display.
            let moved = off(cx, move || {
                if !app::is_hidden(pid) {
                    app::hide(pid);
                }
                ax::move_all_into(pid, bounds)
            })
            .await;
            if moved > 0 {
                break;
            }
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
        off(cx, move || app::unhide(pid)).await;
    }

    open_window(
        LaunchAttempt {
            core,
            id,
            name,
            path,
            target,
            start,
            agents,
            started,
            before,
            all_before,
            instances_before,
            was_running,
            bounds,
            screen,
            is_url,
            asked_for_window,
            document,
            requested_at,
            user_window,
            windowless,
            process_origin,
            single_instance_risk,
            pid,
            launched_at,
        },
        outcome,
        launching,
        catch,
        cx,
    )
    .await
}
