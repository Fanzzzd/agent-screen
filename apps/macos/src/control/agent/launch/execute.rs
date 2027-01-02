//! Starts or finds the target process and arms its window catch.

use super::coordinator::{
    BoundProcess, bind_launch_process, check_launch_gate, launch_move_guard,
    record_reservation_refused,
};
use super::first_window::{
    HiddenColdStart, ReservationOutcome, ShowOnDisplay, hide_while_starting,
    place_hidden_cold_start, reservation_decision, reserve_launch_windows,
};
use super::late_document::{Catcher, Catching};
use super::open_window::open_window;
use super::running::{
    Found, OpenOutcome, PidSearch, ProcessOrigin, claim_cold_start, note_launching,
    spawn_piped_browser, unclaim_and_already_running,
};
use super::{LaunchAttempt, Start};
use super::{Launched, already_running, open_in_background, user_key_window};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, catch::TabGuard, cg, devtools};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::launch::{LaunchId, LaunchMode};
use gpui::{AsyncApp, Entity};
use objc2::MainThreadMarker;
use std::time::Instant;

#[expect(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    reason = "one launch handshake orders reservation, cold start, catching, and window opening"
)]
pub(super) async fn launch_now(
    core: &Entity<Core>,
    launch_id: LaunchId,
    display_lifetime: u64,
    id: DisplayId,
    name: &str,
    path: &std::path::Path,
    target: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let path = path.to_path_buf();
    let agents = start.agents.clone();
    let s = match before_launch(
        core,
        launch_id,
        display_lifetime,
        id,
        &path,
        target,
        start,
        cx,
    )
    .await?
    {
        BeforeLaunch::Ready(before) => *before,
        BeforeLaunch::Done(launched) => return Ok(*launched),
    };
    let started = s.started;
    if !s.was_running {
        off(cx, crate::mac::input::note_regions).await;
    }
    if let Some(intervened) =
        check_launch_gate(core, launch_id, id, display_lifetime, s.was_running, cx)?
    {
        return Ok(intervened);
    }
    // The watch that read the instances before the launch: its first
    // scan was pre-launch, so a process that starts now counts as new.
    let poll_pids = pid_poller(&s.process_watch);
    // The agents' running instance is shared by every session: its window
    // is the one its pipe made for this page, found below, and a catch
    // could take another session's window first.
    let catch = s.initial_catch(agents.is_some()).await;

    let Opened {
        document,
        requested_at,
        user_window,
        spawned,
        windowless,
        launching,
        mut outcome,
        _front_guard,
    } = Beginning {
        core,
        launch_id,
        display_lifetime,
        id,
        name,
        path: &path,
        target,
        document: s.document.clone(),
        start,
        bounds: s.bounds,
        running: s.running,
        fresh: s.fresh,
        was_running: s.was_running,
        is_url: s.is_url,
    }
    .begin(cx)
    .await?;
    let single_instance_risk = s.fresh && !s.instances_before.is_empty();
    let process_origin = ProcessOrigin {
        path: path.clone(),
        spawned,
        only: s.only,
    };
    let search = PidSearch {
        core,
        launch_id,
        display_lifetime,
        id,
        name,
        spawned,
        fresh: s.fresh,
        // A new process of the bundle may be another tool's, started from a
        // shell meanwhile (issue #35): the new instance is the one launchd
        // started with these arguments.
        asked: start.open_arguments(),
        instances_before: &s.instances_before,
        // A new instance of an app that already runs may be one that allows
        // only one: it hands its launch to the running instance and quits.
        single_instance_risk,
    };
    let pid = match search.find(&mut outcome, &poll_pids, cx).await? {
        Found::Pid(pid) => pid,
        Found::Done(launched) => return Ok(*launched),
    };
    let mode = launch_mode(start, agents.is_some(), s.was_running);
    let (pid_bundle, live_identity) = off(cx, move || {
        (app::bundle_id(pid), app::process_identity(pid))
    })
    .await;
    if let Err(err) = bind_launch_process(
        core,
        launch_id,
        BoundProcess {
            pid,
            bundle_id: pid_bundle,
            live_identity,
            was_running: s.was_running,
            mode,
            document: document.as_deref(),
        },
        cx,
    ) {
        drop(catch);
        return Err(err);
    }
    if single_instance_risk && off(cx, process_origin.quit_check(pid)).await {
        return already_running(core, id, name, &s.instances_before, cx).await;
    }
    // Two sessions launching an app at once both see it start; it's the
    // first one's. Its cold start counts from here.
    let launched_at = Instant::now();
    if !s.was_running
        && let Some(intervened) =
            claim_cold_start(core, launch_id, id, display_lifetime, pid, start, cx)?
    {
        drop(catch);
        return Ok(intervened);
    }
    let still_valid = launch_move_guard(
        core,
        launch_id,
        id,
        display_lifetime,
        Some((pid, started)),
        cx,
    );
    // NSApp.activate can unhide a launching app while a provider wait or the
    // catch is still pending. Start hiding before waiting for admission.
    let hide = !s.was_running && !windowless;
    let mut hide_guard =
        hide.then(|| hide_while_starting(pid, std::sync::Arc::clone(&still_valid), cx));
    // The process is known now; a window from `open` may already exist, but
    // hidden. The provider's owner reservation covers windows created from
    // here on, and the exact-window claim still gates moving any window. Only
    // an explicit OmniWM refusal aborts the launch; transient unavailability
    // logs and falls through so provider disappearance does not break launches.
    let window_owner = match reservation_decision(
        reserve_launch_windows(pid, windowless, cx).await,
        name,
        hide,
    ) {
        ReservationOutcome::Continue(owner) => owner,
        ReservationOutcome::Fail(message) => {
            if let Some(guard) = hide_guard.take() {
                guard.stop().await;
            }
            record_reservation_refused(core, launch_id, &message, cx);
            return Err(ControlError::failed(message));
        }
    };
    // A starting app takes accessibility observers only once it has set
    // up; until then, try again, and move any window that beats it.
    let catching = Catching {
        catcher: &s.catcher,
        process_origin: &process_origin,
        single_instance_risk,
        before: &s.before,
        // `open -j` starts a new app hidden; it is hidden again if the app
        // activates itself, so its first window doesn't draw on the user's screen.
        hide,
        was_running: s.was_running,
        asked_for_window: s.asked_for_window,
        started,
        bounds: s.bounds,
        pid,
        still_valid: std::sync::Arc::clone(&still_valid),
    };
    let catch = catching.run(catch, cx).await;
    tracing::debug!(
        "launch: {name} is pid {pid} at {} ms, catching new windows: {}",
        started.elapsed().as_millis(),
        catch.is_some()
    );
    if single_instance_risk && off(cx, process_origin.quit_check(pid)).await {
        if let Some(guard) = hide_guard.take() {
            guard.stop().await;
        }
        return unclaim_and_already_running(core, id, pid, name, &s.instances_before, cx).await;
    }
    // Started hidden: once its windows sit on the display, show them there.
    if !s.was_running
        && !windowless
        && let Some(intervened) = place_hidden_cold_start(
            HiddenColdStart {
                core,
                launch_id,
                display_lifetime,
                id,
                name,
                show: ShowOnDisplay {
                    pid,
                    bounds: s.bounds,
                    display: s.catcher.id,
                    before: s.before.clone(),
                    only_windows: None,
                    reserved: window_owner.is_some(),
                    tabs: s.catcher.tabs.clone(),
                    attempts: super::first_window::PLACEMENT_ATTEMPTS,
                    budget: super::first_window::PLACEMENT_BUDGET,
                },
                hide_guard: hide_guard.take(),
                still_valid: std::sync::Arc::clone(&still_valid),
            },
            cx,
        )
        .await?
    {
        drop(catch);
        return Ok(intervened);
    }

    if let Some(intervened) =
        check_launch_gate(core, launch_id, id, display_lifetime, s.was_running, cx)?
    {
        drop(catch);
        return Ok(intervened);
    }

    open_window(
        LaunchAttempt {
            core,
            launch_id,
            display_lifetime,
            id,
            name,
            path,
            target,
            start,
            agents,
            started,
            tabs: s.catcher.tabs,
            before: s.before,
            all_before: s.all_before,
            instances_before: s.instances_before,
            was_running: s.was_running,
            bounds: s.bounds,
            screen: s.screen,
            is_url: s.is_url,
            asked_for_window: s.asked_for_window,
            document,
            requested_at,
            user_window,
            windowless,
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

/// What a launch reads before it starts the app.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one fact the launch read about the app and its display"
)]
struct Surroundings {
    started: Instant,
    before: std::collections::HashSet<u32>,
    all_before: std::collections::HashSet<u32>,
    fresh: bool,
    only: Option<i32>,
    instances_before: Vec<i32>,
    process_watch: ProcessWatchRef,
    was_running: bool,
    bounds: crate::model::Rect,
    screen: Option<String>,
    is_url: bool,
    asked_for_window: bool,
    document: Option<std::path::PathBuf>,
    catcher: Catcher,
    running: Option<i32>,
}

impl Surroundings {
    async fn initial_catch(&self, piped: bool) -> Option<crate::mac::catch::Catch> {
        let pid = self.running.filter(|_| !self.fresh && !piped)?;
        self.catcher.start(pid).await
    }
}

enum BeforeLaunch {
    Ready(Box<Surroundings>),
    Done(Box<Launched>),
}

#[expect(
    clippy::too_many_arguments,
    reason = "pre-launch scan threads launch ticket, original lifetime, display, app path, and start config"
)]
async fn before_launch(
    core: &Entity<Core>,
    launch_id: LaunchId,
    display_lifetime: u64,
    id: DisplayId,
    path: &std::path::Path,
    target: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Result<BeforeLaunch, ControlError> {
    let started = Instant::now();
    let agents = start.agents.clone();
    // A new instance is a starting app, whatever else runs from the bundle.
    let fresh = start.new_instance();
    // The agents' instance of a browser the user runs is the only one this
    // launch may use (ADR 0022).
    // place_window's reopen goes to the one process it found, never another
    // instance of the bundle.
    let only = agents.as_ref().map(|a| a.pid).or(start.reopen_pid);
    let process_watch =
        std::sync::Arc::new(parking_lot::Mutex::new(app::ProcessWatch::new(path, only)));
    let instances_before = off(cx, pid_poller(&process_watch)).await;
    let was_running = !fresh && !instances_before.is_empty();
    // Only the agents' switches start their browser on their own profile, and
    // this launch has none: `open` would show the page in the user's.
    if agents.is_some() && !was_running {
        return Err(ControlError::failed(
            "the agents' own browser quit as this launch began; call launch_app again",
        ));
    }
    // The process place_window would reopen quit meanwhile: starting the
    // app again would be a cold start nobody asked for.
    if start.reopen_pid.is_some() && !was_running {
        tracing::info!(
            "launch: pid {:?} to reopen is gone; not starting it again",
            start.reopen_pid
        );
        return Ok(BeforeLaunch::Done(Box::new(Launched::without_window(
            false,
            "reopen_failed",
        ))));
    }
    // New windows go straight onto the display, before the user sees them
    // or AeroSpace files them in the user's workspace.
    let bounds = cg::display_bounds(id);
    let (before, all_before, hosts) = windows_before(core, cx).await;
    let tabs = if was_running && agents.is_none() {
        let candidates = hosts
            .into_iter()
            .filter(|w| w.layer == 0 && instances_before.contains(&w.pid))
            .map(|w| agent_screen_model::launch::TabHost {
                target: WindowTarget {
                    pid: w.pid,
                    window_id: w.window,
                },
                bounds: w.bounds,
                on_destination: bounds.contains(w.bounds.mid()),
            })
            .collect();
        TabGuard::new(candidates, &all_before)
    } else {
        TabGuard::default()
    };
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
    // Running-app New Window / URL launches stay paused until
    // `request_running_window` confirms an enabled menu item (#413).
    // Running-document launches arm a document-scoped catch with ADR 0007
    // activity checks so an unrelated user window never moves first.
    let document = match target.filter(|t| was_running && t.starts_with('/')) {
        Some(t) => {
            let path = std::path::PathBuf::from(t);
            off(cx, move || fs_err::canonicalize(path).ok()).await
        }
        None => None,
    };
    let running = instances_before.first().copied();
    if was_running && let Some(pid) = running {
        let early_mode = launch_mode(start, agents.is_some(), true);
        let (pid_bundle, live_identity) = off(cx, move || {
            (app::bundle_id(pid), app::process_identity(pid))
        })
        .await;
        bind_launch_process(
            core,
            launch_id,
            BoundProcess {
                pid,
                bundle_id: pid_bundle,
                live_identity,
                was_running: true,
                mode: early_mode,
                document: document.as_deref(),
            },
            cx,
        )?;
    }
    let limit = was_running.then_some(1);
    let start_paused = asked_for_window && agents.is_none();
    let user_since = (was_running && !asked_for_window)
        .then(|| running.map(|pid| (pid, started)))
        .flatten();
    let can_move = launch_move_guard(core, launch_id, id, display_lifetime, user_since, cx);
    let catcher = Catcher {
        tabs,
        id,
        screen: screen.clone(),
        limit,
        start_paused,
        was_running,
        asked_for_window,
        document: document.clone(),
        can_move,
    };
    Ok(BeforeLaunch::Ready(Box::new(Surroundings {
        started,
        before,
        all_before,
        fresh,
        only,
        instances_before,
        process_watch,
        was_running,
        bounds,
        screen,
        is_url,
        asked_for_window,
        document,
        catcher,
        running,
    })))
}

/// The windows already on screen or claimed by any display, which are not
/// new, and every window of any kind (minimized, hidden and on other Spaces
/// too, as the app's own list names them: a busy app's undescribed window
/// is a new one (#270), never the user's minimized one).
async fn windows_before(
    core: &Entity<Core>,
    cx: &mut AsyncApp,
) -> (
    std::collections::HashSet<u32>,
    std::collections::HashSet<u32>,
    Vec<agent_screen_model::open_menu::Listed>,
) {
    let hosts = off(cx, || {
        cg::on_screen_listed()
            .into_iter()
            .filter(|w| {
                (0..=8).contains(&w.layer) && w.bounds.width > 40.0 && w.bounds.height > 40.0
            })
            .collect::<Vec<_>>()
    })
    .await;
    let mut before: std::collections::HashSet<u32> = hosts.iter().map(|w| w.window).collect();
    before.extend(core.read_with(cx, |c, _| {
        c.displays
            .list
            .iter()
            .flat_map(|d| d.records.keys().copied())
            .collect::<Vec<_>>()
    }));
    let mut all_before = off(cx, cg::all_ids).await;
    all_before.extend(before.iter().copied());
    (before, all_before, hosts)
}

fn launch_mode(start: &Start, has_agents: bool, was_running: bool) -> LaunchMode {
    if start.reopen_only.is_some() || start.reopen_pid.is_some() {
        LaunchMode::Reopen {
            only_window: start.reopen_only,
        }
    } else if has_agents || start.shared_instance {
        LaunchMode::AgentsBrowser
    } else if was_running {
        LaunchMode::RunningApp
    } else {
        LaunchMode::ColdStart
    }
}

/// One launch's process watch, shared by the scan before the launch and the
/// polls after it (`app::ProcessWatch`: its first scan must be pre-launch).
type ProcessWatchRef = std::sync::Arc<parking_lot::Mutex<app::ProcessWatch>>;

fn pid_poller(watch: &ProcessWatchRef) -> impl Fn() -> Vec<i32> + Clone + Send + 'static {
    let watch = std::sync::Arc::clone(watch);
    move || watch.lock().poll_running_pids()
}

struct Opened {
    document: Option<std::path::PathBuf>,
    requested_at: Instant,
    user_window: Option<WindowTarget>,
    spawned: Option<i32>,
    windowless: bool,
    launching: Option<crate::mac::catch::Launching>,
    outcome: OpenOutcome,
    /// Gives the user's front app the front back; dropped with the launch.
    _front_guard: Option<crate::mac::launch_front::Guard>,
}

struct Beginning<'a> {
    core: &'a Entity<Core>,
    launch_id: LaunchId,
    display_lifetime: u64,
    id: DisplayId,
    name: &'a str,
    path: &'a std::path::Path,
    target: Option<&'a str>,
    document: Option<std::path::PathBuf>,
    start: &'a Start,
    bounds: crate::model::Rect,
    running: Option<i32>,
    fresh: bool,
    was_running: bool,
    is_url: bool,
}

impl Beginning<'_> {
    async fn begin(self, cx: &mut AsyncApp) -> Result<Opened, ControlError> {
        let Self {
            core,
            launch_id,
            display_lifetime,
            id,
            name,
            path,
            target,
            document,
            start,
            bounds,
            running,
            fresh,
            was_running,
            is_url,
        } = self;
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
                let (path, given) = (path.to_path_buf(), first.is_some());
                move || devtools::is_chromium(&path) && (!given || app::handles_web(&path))
            })
            .await;
        let mut spawned = None;
        // The agents' instance starts with no window, and its first comes
        // through its pipe at the display's frame (ADR 0022).
        let mut windowless = false;
        let opening = if piped {
            let allowed = launch_move_guard(core, launch_id, id, display_lifetime, None, cx);
            spawn_piped_browser(core, path, bounds, first.as_deref(), start, allowed, cx)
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
                open_in_background(path.to_path_buf(), first, !was_running, start, cx)
                    .await
                    .ok_or_else(could_not_open)?,
            ),
            None => None,
        };
        // How `open` ended: None while it runs, or without one.
        let outcome = OpenOutcome {
            opening,
            finished: None,
        };

        Ok(Opened {
            document,
            requested_at,
            user_window,
            spawned,
            windowless,
            launching,
            outcome,
            _front_guard,
        })
    }
}
