//! Starts or finds the target process and arms its window catch.

use super::first_window::{
    ColdLaunchAction, Placement, ShowOnDisplay, ValidityCheck, cold_launch_action,
    hide_while_starting, launch_recovery, reserve_launch_windows, show_on_display,
};
use super::open_window::open_window;
use super::running::{note_launching, spawn_piped_browser, unclaim_and_already_running};
use super::watch::LATE_WINDOW_WAIT;
use super::{LaunchAttempt, Start};
use super::{Launched, already_running, open_in_background, user_key_window};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, ax, catch::TabGuard, cg, devtools};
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
            && let Some(Ok(ok)) = self
                .opening
                .as_ref()
                .map(std::sync::mpsc::Receiver::try_recv)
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
            // SAFETY: `kill` with signal 0 only checks that the pid exists; it sends no signal and touches no memory.
            let alive_by_signal = here && unsafe { libc::kill(pid, 0) } == 0;
            agent_screen_model::launch::has_quit(here, alive_by_signal, alive)
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one launch handshake orders reservation, cold start, catching, and window opening"
)]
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
    let s = match before_launch(core, id, &path, target, start, cx).await {
        Ok(before) => before,
        Err(launched) => return Ok(*launched),
    };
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
        id,
        name,
        path: &path,
        target,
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
    if single_instance_risk && off(cx, process_origin.quit_check(pid)).await {
        return already_running(core, id, name, &s.instances_before, cx).await;
    }
    // Two sessions launching an app at once both see it start; it's the
    // first one's. Its cold start counts from here.
    let launched_at = Instant::now();
    if !s.was_running {
        claim_cold_start(core, id, pid, start, cx);
    }
    let still_valid = validity_guard(core, id, cx);
    // NSApp.activate can unhide a launching app while a provider wait or the
    // catch is still pending. Start hiding before waiting for admission.
    let hide = !s.was_running && !windowless;
    let mut hide_guard =
        hide.then(|| hide_while_starting(pid, std::sync::Arc::clone(&still_valid), cx));
    // The process is known now; a window from `open` may already exist, but
    // hidden. The provider's owner reservation covers windows created from
    // here on, and the exact-window claim still gates moving any window. A
    // refusal is not an unsupported provider: future windows are unprotected.
    let _window_owner = match reserve_launch_windows(pid, windowless, cx).await {
        Ok(owner) => owner,
        Err(error) => {
            if let Some(guard) = hide_guard.take() {
                guard.stop().await;
            }
            let detail = format!("Agent Screen could not reserve its windows with OmniWM: {error}");
            return Err(ControlError::failed(launch_recovery(name, &detail, hide)));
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
        asked_for_window: s.asked_for_window,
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
    if !s.was_running && !windowless {
        let placement = show_on_display(
            ShowOnDisplay {
                pid,
                bounds: s.bounds,
                display: s.catcher.id,
                before: s.before.clone(),
                tabs: s.catcher.tabs.clone(),
                attempts: super::first_window::PLACEMENT_ATTEMPTS,
                budget: super::first_window::PLACEMENT_BUDGET,
            },
            hide_guard.take(),
            std::sync::Arc::clone(&still_valid),
            cx,
        )
        .await;
        if matches!(placement, Placement::Incomplete { .. }) {
            let check = std::sync::Arc::clone(&still_valid);
            off(cx, move || {
                let provider_confirmation = crate::mac::claims::requires_confirmation();
                let has_unplaced = cg::has_normal_window(pid);
                if let ColdLaunchAction::Continue { unhide: true } =
                    cold_launch_action(false, placement, provider_confirmation, has_unplaced)
                    && check()
                {
                    app::unhide(pid);
                }
            })
            .await;
            tracing::debug!(
                "launch: {name} (pid {pid}) had no confirmed window after initial placement; continuing to open_window"
            );
        }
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

/// What a launch reads before it starts the app.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one fact the launch read about the app and its display"
)]
struct Surroundings {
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
    catcher: Catcher,
    running: Option<i32>,
}

impl Surroundings {
    async fn initial_catch(&self, piped: bool) -> Option<crate::mac::catch::Catch> {
        let pid = self.running.filter(|_| !self.fresh && !piped)?;
        self.catcher.start(pid).await
    }
}

async fn before_launch(
    core: &Entity<Core>,
    id: DisplayId,
    path: &std::path::Path,
    target: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Result<Surroundings, Box<Launched>> {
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
    // The process place_window would reopen quit meanwhile: starting the
    // app again would be a cold start nobody asked for.
    if start.reopen_pid.is_some() && !was_running {
        tracing::info!(
            "launch: pid {:?} to reopen is gone; not starting it again",
            start.reopen_pid
        );
        return Err(Box::new(Launched::without_window(false, "reopen_failed")));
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
    // A running app may be the user's: take only the window Agent Screen
    // opens, and stay paused until `request_running_window` confirms an
    // enabled New Window menu item so an unrelated user window opened during
    // menu inspection is never grabbed (#413). A starting app's windows are
    // all Agent Screen's.
    let limit = was_running.then_some(1);
    let start_paused = asked_for_window && agents.is_none();
    let catcher = Catcher {
        tabs,
        id,
        screen: screen.clone(),
        limit,
        start_paused,
    };
    let running = instances_before.first().copied();
    Ok(Surroundings {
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
        catcher,
        running,
    })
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

struct Catcher {
    tabs: TabGuard,
    id: DisplayId,
    screen: Option<String>,
    limit: Option<usize>,
    start_paused: bool,
}

impl Catcher {
    async fn start(&self, pid: i32) -> Option<crate::mac::catch::Catch> {
        let (id, screen, limit) = (self.id, self.screen.clone(), self.limit);
        crate::mac::catch::Catch::for_launch(
            pid,
            id,
            screen,
            limit,
            self.start_paused,
            self.tabs.clone(),
        )
        .await
    }
}

enum Found {
    Pid(i32),
    /// The launch is answered already: the app was running and quit.
    Done(Box<Launched>),
}

struct PidSearch<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    name: &'a str,
    spawned: Option<i32>,
    fresh: bool,
    asked: Vec<String>,
    instances_before: &'a [i32],
    single_instance_risk: bool,
}

impl PidSearch<'_> {
    async fn find(
        &self,
        outcome: &mut OpenOutcome,
        poll_pids: &(impl Fn() -> Vec<i32> + Clone + Send + 'static),
        cx: &mut AsyncApp,
    ) -> Result<Found, ControlError> {
        let (core, id, name) = (self.core, self.id, self.name);
        let could_not_open = || ControlError::failed(format!("could not open {name}"));
        let mut pid = None;
        // One that restarted itself under another pid matches neither, so
        // the first new one is it after all.
        let mut other = None;
        for _ in 0..200 {
            // Started here: its pid is known.
            if self.spawned.is_some() {
                pid = self.spawned;
                break;
            }
            let now = off(cx, poll_pids.clone()).await;
            pid = if self.fresh {
                let new: Vec<i32> = now
                    .into_iter()
                    .filter(|p| !self.instances_before.contains(p))
                    .collect();
                other = other.or_else(|| new.first().copied());
                let asked = self.asked.clone();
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
            if self.single_instance_risk
                && other.is_none()
                && matches!(outcome.finished, Some((true, at)) if at.elapsed() > Duration::from_millis(500))
            {
                return already_running(core, id, name, self.instances_before, cx)
                    .await
                    .map(|launched| Found::Done(Box::new(launched)));
            }
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
        if pid.is_none() && other.is_some() {
            tracing::info!(
                "launch: no new instance of {name} matched its launch; taking {other:?}"
            );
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
        Ok(Found::Pid(pid))
    }
}

fn validity_guard(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> ValidityCheck {
    let guards = core.update(cx, |c, _| {
        let d = c.displays.get(id)?;
        let lifetime = d.lifetime;
        if d.takeover || !c.displays.is_same_live_display(id, lifetime) {
            return None;
        }
        Some((c.live_flag(id, lifetime)?, c.forwarder(id)))
    });
    match guards {
        Some((live_flag, forwarder)) => std::sync::Arc::new(move || {
            live_flag.load(std::sync::atomic::Ordering::Acquire) && !forwarder.agent_stopped()
        }),
        None => std::sync::Arc::new(|| false),
    }
}

fn claim_cold_start(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    start: &Start,
    cx: &mut AsyncApp,
) {
    let ours = start.shared_instance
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

struct Catching<'a> {
    catcher: &'a Catcher,
    process_origin: &'a ProcessOrigin,
    single_instance_risk: bool,
    before: &'a std::collections::HashSet<u32>,
    hide: bool,
    asked_for_window: bool,
    bounds: crate::model::Rect,
    pid: i32,
    still_valid: ValidityCheck,
}

impl Catching<'_> {
    async fn run(
        &self,
        mut catch: Option<crate::mac::catch::Catch>,
        cx: &mut AsyncApp,
    ) -> Option<crate::mac::catch::Catch> {
        let (pid, bounds, hide, asked_for_window) =
            (self.pid, self.bounds, self.hide, self.asked_for_window);
        let id = self.catcher.id;
        let deadline = Instant::now() + super::first_window::PLACEMENT_BUDGET;
        for _ in 0..100 {
            if catch.is_some()
                || !(self.still_valid)()
                || self.single_instance_risk && off(cx, self.process_origin.quit_check(pid)).await
            {
                break;
            }
            catch = self.catcher.start(pid).await;
            let seen = self.before.clone();
            let tabs = self.catcher.tabs.clone();
            let check = std::sync::Arc::clone(&self.still_valid);
            cx.background_executor()
                .spawn(async move {
                    if !check() {
                        return;
                    }
                    let _budget = crate::mac::claims::confirm_before(deadline);
                    if hide && !app::is_hidden(pid) {
                        app::hide(pid);
                    }
                    // Never grab an arbitrary on-screen window of an already-running
                    // app before `request_running_window` asks it for a new window (#413).
                    if !asked_for_window {
                        for window_id in cg::on_screen_ids_where(|p, layer, bounds| {
                            p == pid && layer == 0 && bounds.width > 40.0 && bounds.height > 40.0
                        }) {
                            if !check() || Instant::now() >= deadline {
                                break;
                            }
                            if !seen.contains(&window_id)
                                && !tabs.blocks(WindowTarget { pid, window_id })
                                && crate::mac::claims::claim(window_id, id)
                                && let Err(e) = ax::move_into_if(
                                    WindowTarget { pid, window_id },
                                    bounds,
                                    &*check,
                                )
                            {
                                tracing::debug!("launch: couldn't move window {window_id} of pid {pid} into place: {e:?}");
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
        catch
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
    id: DisplayId,
    name: &'a str,
    path: &'a std::path::Path,
    target: Option<&'a str>,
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
            id,
            name,
            path,
            target,
            start,
            bounds,
            running,
            fresh,
            was_running,
            is_url,
        } = self;
        // A running app given a file: its window is the one that shows the
        // file, whenever it comes, and never one the user opens meanwhile.
        let document = target
            .filter(|t| was_running && t.starts_with('/'))
            .and_then(|t| fs_err::canonicalize(t).ok());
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
            spawn_piped_browser(core, name, path, bounds, first.as_deref(), start, cx)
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
