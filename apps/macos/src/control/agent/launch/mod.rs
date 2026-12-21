//! Resolves app launches, browser profiles, and their control replies.

mod execute;
mod find_ours;
mod first_window;
mod open_window;
pub(super) mod plan;
pub(super) mod running;
mod settle;
mod shared_retry;
pub(super) mod watch;

use self::execute::{OpenOutcome, ProcessOrigin, launch_now};
use self::plan::{PageWindow, browser_plan, fit_agents_window};
use self::shared_retry::SharedRetry;
use super::Args;
use super::displays::lifetime::input_display;
use super::screenshot::{display_scale, in_shot};
use super::windows::reopen::{ReopenCascade, ReopenWatchGuard};
use super::windows::strays::Holders;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, ax, devtools, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::agent_browser::{Plan, without_debugging_port};
use agent_screen_model::placement::Holder;
use agent_screen_model::window_turn;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Arguments and environment for a new instance of an app.
#[derive(Clone, Default)]
pub(super) struct Start {
    pub(in crate::control::agent) arguments: Vec<String>,
    pub(in crate::control::agent) environment: Vec<(String, String)>,
    /// The agents' instance of a browser the user runs, which takes the
    /// new window (ADR 0022).
    agents: Option<AgentsInstance>,
    /// This start is the agents' instance's (ADR 0022), shared by every
    /// session: no display holds it as an app it started.
    shared_instance: bool,
    /// `place_window`'s reopen of this one closed window of a running app
    /// (#413): no New Window press, and only this window answers.
    reopen_only: Option<u32>,
    /// `place_window`'s reopen of a running app (#413): only this process
    /// answers, and one that quit is never started again in its place.
    reopen_pid: Option<i32>,
}

impl Start {
    pub(super) fn reopen(window: Option<u32>, pid: i32) -> Self {
        Self {
            reopen_only: window,
            reopen_pid: Some(pid),
            ..Self::default()
        }
    }
}

/// The agents' own instance of a Chromium browser (ADR 0022), running as
/// `pid` with Agent Screen's pipe.
#[derive(Clone)]
struct AgentsInstance {
    pid: i32,
}

/// The target and the observations made while starting or finding its process.
#[expect(
    clippy::struct_excessive_bools,
    reason = "a record of independent yes/no observations about one launch"
)]
struct LaunchAttempt<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    name: &'a str,
    path: std::path::PathBuf,
    target: Option<&'a str>,
    start: &'a Start,
    agents: Option<AgentsInstance>,
    started: Instant,
    tabs: crate::mac::catch::TabGuard,
    before: std::collections::HashSet<u32>,
    all_before: std::collections::HashSet<u32>,
    instances_before: Vec<i32>,
    was_running: bool,
    bounds: Rect,
    screen: Option<String>,
    is_url: bool,
    asked_for_window: bool,
    document: Option<std::path::PathBuf>,
    requested_at: Instant,
    user_window: Option<WindowTarget>,
    windowless: bool,
    process_origin: ProcessOrigin,
    single_instance_risk: bool,
    pid: i32,
    launched_at: Instant,
}

/// Opens a running app's window and keeps its guards through placement.
struct PendingWindow {
    // Drop the reopen watch and keyboard hold before releasing the App Turn,
    // the launch mark, and the catch.
    reopen_cascade: Option<ReopenCascade>,
    reopen_watch: Option<ReopenWatchGuard>,
    hold: Option<crate::mac::key_hold::Hold>,
    launch_turn: Option<crate::mac::app_turn::Held>,
    outcome: OpenOutcome,
    launching: Option<crate::mac::catch::Launching>,
    catch: Option<crate::mac::catch::Catch>,
    pipe_page: Option<(String, PageWindow)>,
    closed_reopenable: std::collections::HashSet<u32>,
    stale_reopen: Vec<(DisplayId, u32)>,
    reopen_refusal: Option<&'static str>,
}

/// Open an app in the background and place its new window on a display.
/// A URL with a scheme, or an existing file; `~/` means the home folder.
pub(super) fn open_target(text: &str) -> Result<String, ControlError> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        return open_target(&format!("{home}/{rest}"));
    }
    if text.starts_with('/') {
        return if std::path::Path::new(text).exists() {
            Ok(text.to_string())
        } else {
            Err(ControlError::not_found(format!("no file at {text}")))
        };
    }
    let scheme = text.split_once(':').map(|(s, _)| s);
    if scheme.is_some_and(|s| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    }) {
        Ok(text.to_string())
    } else {
        Err(ControlError::invalid(
            "open takes a URL such as https://example.com or an absolute file path",
        ))
    }
}

/// Test builds may turn off the fallback for a browser that refuses the
/// agents' instance (ADR 0022), so a test beside the user's own browser
/// fails there, records nothing and never opens a window in theirs.
pub(super) fn no_shared_fallback_for_tests() -> bool {
    cfg!(debug_assertions) && std::env::var("AGENTSCREEN_NO_SHARED_FALLBACK").as_deref() == Ok("1")
}

/// Test builds may hold the launch, so a test can start another copy of
/// the app while it waits (issue #35).
pub(super) fn hold_launch_for_tests() {
    if cfg!(debug_assertions)
        && let Some(ms) = std::env::var("AGENTSCREEN_OPEN_DELAY_MS")
            .ok()
            .and_then(|v| v.parse().ok())
    {
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// `open -g`: without activating, like OpenConfiguration.activates = false.
pub(super) async fn open_in_background(
    app: std::path::PathBuf,
    target: Option<String>,
    hidden: bool,
    start: &Start,
    cx: &mut AsyncApp,
) -> Option<std::sync::mpsc::Receiver<bool>> {
    let new_instance = start.new_instance();
    let arguments = start.open_arguments();
    let environment = start.environment.clone();
    cx.background_executor()
        .spawn(async move {
            hold_launch_for_tests();
            let mut open = std::process::Command::new("/usr/bin/open");
            open.arg("-g");
            if new_instance {
                open.arg("-n");
            }
            for (name, value) in &environment {
                open.arg("--env").arg(format!("{name}={value}"));
            }
            // A starting app draws its first window wherever macOS puts it,
            // on the user's screen; hidden, it draws nothing until moved.
            if hidden {
                open.arg("-j");
            }
            match target {
                Some(target) => open.arg("-a").arg(&app).arg(target),
                None => open.arg(&app),
            };
            open.arg("--args").args(&arguments);
            // `open` returns once the app has finished starting, a second
            // or more; the caller watches for the process meanwhile, and
            // hears whether `open` succeeded when it ends.
            let mut child = match open.spawn() {
                Ok(child) => child,
                Err(error) => {
                    tracing::warn!("open spawn failed for {}: {error}", app.display());
                    return None;
                }
            };
            let (done, outcome) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let ok = child.wait().is_ok_and(|s| s.success());
                if !ok {
                    tracing::warn!("open failed for {}", app.display());
                }
                // The reader may have stopped waiting for the outcome.
                done.send(ok).ok();
            });
            Some(outcome)
        })
        .await
}

pub(super) async fn open_url_in_background(
    path: std::path::PathBuf,
    url: String,
    cx: &mut AsyncApp,
) -> bool {
    match open_in_background(path, Some(url), false, &Start::default(), cx).await {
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
    }
}

/// Wait, at most 10 s, until the browser window's page has loaded. A
/// window without a page, as another app's, returns at once.
pub(super) async fn wait_for_page(target: WindowTarget, cx: &mut AsyncApp) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        let page = cx
            .background_executor()
            .spawn(async move { ax::page(target) })
            .await;
        let done = match page {
            ax::Page::Loading => false,
            ax::Page::NoWindow | ax::Page::Blank => started.elapsed() > Duration::from_secs(3),
            ax::Page::Loaded | ax::Page::Unknown => true,
        };
        if done {
            tracing::debug!(
                "launch: page {page:?} at {} ms",
                started.elapsed().as_millis()
            );
            return;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    tracing::info!("launch: page still loading after 10 s");
}

/// Wait until `target`, a running browser's new window made at
/// `created`, shows the page the agent's URL opened: that URL, or any
/// address after the one it showed first, as a redirect to https or www
/// shows. A browser sent a URL with `open` opens it in its key window:
/// until the new window has it, handing key focus back to the user's
/// window could make the browser open it there (#110). After 2 s from the
/// window's start, the URL has gone out and a slow page doesn't need the
/// user's focus: whether the page came by then. Blocks.
pub(super) fn shows_url(target: WindowTarget, url: &str, created: Instant) -> bool {
    // What the window showed first, as a new tab page, before the URL.
    let mut first = None;
    while created.elapsed() < Duration::from_secs(2) {
        if let Some(shown) = ax::web_url(target) {
            let first = first.get_or_insert_with(|| shown.clone());
            if agent_screen_model::launch::same_page(url, &shown) || shown != *first {
                tracing::debug!(
                    "launch: the new window shows {shown:?} at {} ms",
                    created.elapsed().as_millis()
                );
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    tracing::info!("launch: the new window didn't show the agent's page within 2 s");
    false
}

/// The user's window of app `pid` that has its key focus, when it is off
/// the Agent Displays: the one a new window of the agent's takes it from.
pub(super) fn user_key_window(pid: i32) -> Option<WindowTarget> {
    let id = ax::focused_window_id(pid)?;
    let window = windows::find(id)?;
    (!crate::mac::input::on_agent_display_at(window.bounds)).then_some(window.target)
}

/// Where app `pid`'s document windows are when none is on the user's
/// screen: each Agent Display that has one, labelled, with who has it, as
/// the session of display `id` sees them. Empty when one is on the user's
/// screen or it has none on screen.
async fn windows_away(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    cx: &mut AsyncApp,
) -> Vec<(String, Holder)> {
    let holders = core.read_with(cx, |c, _| Holders::of(c, id));
    off(cx, move || {
        let windows: Vec<windows::Window> = windows::all()
            .into_iter()
            .filter(|w| w.target.pid == pid && w.layer == 0)
            .collect();
        if windows
            .iter()
            .any(|w| windows::display_role(w).accepts_window_request())
        {
            return Vec::new();
        }
        let mut away: Vec<(String, Holder)> = Vec::new();
        for w in &windows {
            let (holder, label) = holders.at_named(w.target.window_id, &w.bounds);
            let label = label.unwrap_or_else(|| "another display".into());
            if !away.iter().any(|(l, _)| *l == label) {
                away.push((label, holder));
            }
        }
        away
    })
    .await
}

/// The window of running app `pid` that another live Agent Session holds
/// on its display, as display `id`'s session reads it in `turns`.
pub(super) async fn held_turn(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    cx: &mut AsyncApp,
) -> Option<window_turn::Entry> {
    let holders: Vec<DisplayId> = core.read_with(cx, |c, _| {
        let probe = WindowTarget {
            pid: 0,
            window_id: 0,
        };
        c.displays
            .list
            .iter()
            .filter(|d| d.is_live())
            .filter(|d| c.displays.held_by(id, probe, Some(d.id)).is_some())
            .map(|d| d.id)
            .collect()
    });
    if holders.is_empty() {
        return None;
    }
    let found = off(cx, move || {
        holders
            .into_iter()
            .flat_map(|o| {
                windows::on_display(o)
                    .into_iter()
                    .filter(|w| w.target.pid == pid && w.layer == 0)
                    .map(move |w| (o, w))
            })
            .collect::<Vec<_>>()
    })
    .await;
    core.read_with(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        found.into_iter().find_map(|(on, w)| {
            let held = c.displays.held_by_at(id, w.target, Some(on), now_ms)?;
            c.displays
                .turn_entry(&held, w.target.window_id, &w.app, now_ms)
        })
    })
}

/// What `launch_app` did.
pub(super) struct Launched {
    pub(super) window: Option<windows::Window>,
    was_running: bool,
    /// Why the launch returned this window or none. For an app Agent Screen started:
    /// `still_starting`, none yet; one it opens soon moves onto the display.
    /// For a running app: `existing_window`, the file shows in a window it
    /// had; `still_opening`, the file's window hasn't come yet;
    /// `just_started`, the user or another session started it moments ago
    /// and it isn't ready; `no_new_window`, its menus have no New Window;
    /// `app_busy`, that item is greyed out; `menus_unreadable`, its menus
    /// can't be read or used. With `display_window`, a running app that
    /// couldn't open a new window opened the URL in a window this display holds.
    pub(super) reason: Option<&'static str>,
    /// The process, when this launch started it.
    pid: Option<i32>,
    /// The window opened in the user's own process of a browser that
    /// refuses the agents' instance (ADR 0022).
    shared: bool,
    /// The running app's window another live Agent Session holds, when
    /// the launch opened none for that reason.
    turns: Option<window_turn::Entry>,
    tab: Option<crate::mac::catch::BlockedTab>,
    /// When the launch opened none and none of the running app's windows
    /// is on the user's screen: the Agent Displays its windows are on, with
    /// who has each, so the reply doesn't send the agent to the user's
    /// screen.
    windows_on: Vec<(String, Holder)>,
}

impl Launched {
    fn without_window(was_running: bool, reason: &'static str) -> Self {
        Self {
            window: None,
            was_running,
            reason: Some(reason),
            pid: None,
            shared: false,
            turns: None,
            tab: None,
            windows_on: Vec::new(),
        }
    }
}

pub(super) async fn launch(
    core: &Entity<Core>,
    id: DisplayId,
    name: &str,
    target: Option<&str>,
    start: &Start,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let resolving = Instant::now();
    let path = resolve_app(name, cx).await?;
    // A plain file URL is its file, except for a browser, which opens it as
    // a page: then the URL route gives it a window of its own first. So
    // does a file path: a running browser opens one as a tab of its front
    // window, which may be the user's, and makes no window (#168).
    let browser = match target.filter(|t| t.starts_with("file://") || t.starts_with('/')) {
        Some(_) => {
            let path = path.clone();
            cx.background_executor()
                .spawn(async move { app::handles_web(&path) })
                .await
        }
        None => false,
    };
    let file = file_target(target, browser)?;
    let target = file.as_deref().or(target);
    tracing::debug!(
        "launch: {name} found in {} ms",
        resolving.elapsed().as_millis()
    );
    claim_launch_slot(core, &path, name, cx).await?;
    // A catch kept on this app would race the launch's own for its window:
    // on every process of it, since the user's browser and the agents'
    // instance run from one bundle.
    let pids = off(cx, {
        let path = path.clone();
        move || app::processes_of(&path)
    })
    .await;
    core.update(cx, |c, _| pause_kept(c, &pids, true));
    // The idle quit never closes the agents' instance while this launch
    // may open a window in it; a quit that started ends first, so the plan
    // below finds the instance gone.
    let _hold = off(cx, {
        let path = path.clone();
        move || devtools::is_chromium(&path).then(devtools::hold_agents)
    })
    .await;
    // Decided while this launch holds the app, so two sessions don't both
    // start the agents' instance.
    // A reopen of one window goes to the process that has it, as asked.
    let (plan, profile) = if start.reopen_only.is_some() || start.reopen_pid.is_some() {
        (Plan::AsAsked, None)
    } else {
        off(cx, {
            let (path, arguments) = (path.clone(), start.arguments.clone());
            move || browser_plan(&path, &arguments)
        })
        .await
    };
    // One left from an earlier run of Agent Screen has no pipe, the only
    // way to open its window without activating it: it quits, and a new one
    // starts.
    let plan = match replace_pipeless(plan, profile.as_deref(), name, cx).await {
        Ok(plan) => plan,
        Err(err) => {
            end_launch(core, &path, &pids, cx);
            return Err(err);
        }
    };
    let asked = start;
    let shared = plan == Plan::Shared;
    // Beside the user's own browser, a test never opens a window in it.
    if shared && no_shared_fallback_for_tests() {
        end_launch(core, &path, &pids, cx);
        return Err(ControlError::failed(format!(
            "{name} would open in the user's own process, and the shared fallback is off for this test"
        )));
    }
    let starting = matches!(plan, Plan::Start(_));
    let made_profile = profile.as_ref().is_some_and(|p| !p.exists());
    let start = start_for(plan, profile.is_some(), start, name);
    let result = match &start.agents {
        Some(agents) if start.new_instance() => Err(ControlError::failed(format!(
            "the agents' own {name} already runs (pid {}), separate from the user's, and arguments and environment apply only when it starts. Call launch_app without them for a new window in it, or pass --user-data-dir with another folder for a separate instance",
            agents.pid
        ))),
        _ => launch_now(core, id, name, &path, target, &start, cx).await,
    };
    let (result, shared) = SharedRetry {
        core,
        id,
        name,
        path: &path,
        target,
        asked,
        profile: profile.as_deref(),
        made_profile,
        starting,
    }
    .run(result, shared, cx)
    .await;
    let result = result.map(|l| Launched { shared, ..l });
    // The agents' instance's window, too big for the display, as Dia's
    // first one is: fit it through Chromium, which Dia follows.
    let agents_window = starting || start.agents.is_some();
    let result = match result {
        Ok(l) if agents_window && !shared => Ok(fit_agents_window(l, id, cx).await),
        other => other,
    };
    end_launch(core, &path, &pids, cx);
    result
}

async fn resolve_app(name: &str, cx: &mut AsyncApp) -> Result<std::path::PathBuf, ControlError> {
    use agent_screen_model::launch::AppLookupError;
    let asked = name.to_string();
    match off(cx, move || app::resolve_detailed(&asked)).await {
        Ok(path) => Ok(path),
        Err(AppLookupError::NotFound) => Err(ControlError::not_found(format!(
            "no app named {name}; give its bundle id, or the absolute path of its .app bundle if Launch Services doesn't list it, as for a build under /tmp"
        ))),
        Err(AppLookupError::Ambiguous(candidates)) => {
            let list = candidates
                .iter()
                .map(|c| match &c.bundle_id {
                    Some(id) => format!("{} ({}, {})", c.name, id, c.path.display()),
                    None => format!("{} ({})", c.name, c.path.display()),
                })
                .collect::<Vec<_>>()
                .join("; ");
            Err(ControlError::invalid(format!(
                "ambiguous app name {name}; matched multiple installed apps: {list}. Pass the exact app name, bundle id, or .app path"
            )))
        }
    }
}

async fn replace_pipeless(
    plan: Plan,
    profile: Option<&std::path::Path>,
    name: &str,
    cx: &mut AsyncApp,
) -> Result<Plan, ControlError> {
    let (Plan::Replace(old), Some(profile)) = (&plan, profile) else {
        return Ok(plan);
    };
    let old = *old;
    tracing::info!("launch: the agents' {name} {old} has no pipe; quitting it to start anew");
    if !off(cx, move || quit_and_wait(old)).await {
        return Err(ControlError::failed(format!(
            "the agents' own {name} (pid {old}), left from an earlier run of Agent Screen, didn't quit within 5 s; ask the user to quit it, then call launch_app again"
        )));
    }
    Ok(Plan::Start(agent_screen_model::agent_browser::switches(
        profile,
    )))
}

fn start_for(plan: Plan, has_profile: bool, start: &Start, name: &str) -> Start {
    match plan {
        Plan::Start(switches) => {
            tracing::info!("launch: starting the agents' instance of {name}");
            let mut start = Start {
                arguments: without_debugging_port(&start.arguments),
                ..start.clone()
            }
            .with_switches(switches);
            start.shared_instance = true;
            start
        }
        Plan::Reuse(pid) if has_profile => Start {
            agents: Some(AgentsInstance { pid }),
            ..start.clone()
        },
        _ => start.clone(),
    }
}

async fn claim_launch_slot(
    core: &Entity<Core>,
    path: &std::path::Path,
    name: &str,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    for _ in 0..450 {
        if core.update(cx, |c, _| c.launching.insert(path.to_path_buf())) {
            return Ok(());
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
    Err(ControlError::failed(format!(
        "another session is still launching {name}; try again shortly"
    )))
}

fn pause_kept(c: &mut Core, pids: &[i32], on: bool) {
    for (_, kept) in &c.kept_catches {
        if pids.contains(&kept.pid()) {
            kept.pause(on);
        }
    }
}

fn end_launch(core: &Entity<Core>, path: &std::path::Path, pids: &[i32], cx: &mut AsyncApp) {
    core.update(cx, |c, _| {
        pause_kept(c, pids, false);
        c.launching.remove(path);
    });
}

fn quit_and_wait(old: i32) -> bool {
    app::terminate(old);
    (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: `kill` with signal 0 only checks that the pid exists; it sends no signal and touches no memory.
        (unsafe { libc::kill(old, 0) }) != 0
    })
}

/// The answer when the instance a launch started quit at once, as an app
/// that allows one instance does, passing its arguments to the running one
/// (#29): that instance's window on the display, or an error that says the
/// app is already running.
pub(super) async fn already_running(
    core: &Entity<Core>,
    id: DisplayId,
    name: &str,
    running: &[i32],
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    tracing::info!(
        "launch: {name} quit at once; it allows one instance, already running as {running:?}"
    );
    let on_display: std::collections::HashSet<u32> = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| d.records.keys().copied().collect())
            .unwrap_or_default()
    });
    let running = running.to_vec();
    let theirs = running.clone();
    let window = off(cx, move || {
        windows::on_display(id).into_iter().find(|w| {
            theirs.contains(&w.target.pid)
                && w.layer == 0
                && on_display.contains(&w.target.window_id)
        })
    })
    .await;
    match window {
        Some(window) => Ok(Launched {
            window: Some(window),
            was_running: true,
            reason: Some("already_running"),
            pid: None,
            shared: false,
            turns: None,
            tab: None,
            windows_on: Vec::new(),
        }),
        None => Err(ControlError::failed(format!(
            "{name} is already running (pid {}) and allows only one instance: the new instance quit at once and passed its arguments to the running one, which has no window on this display. Ask the user to quit {name}, then call launch_app again; or call launch_app without arguments and environment to ask the running app for a new window",
            running.first().copied().unwrap_or_default()
        ))),
    }
}

/// What a launch opens in place of `target`, if anything: a file URL's file
/// for an app that isn't a browser, and a file path's URL for a browser,
/// which opens either as a page. A file URL's file must exist; `open_target`
/// checked a path's.
pub(super) fn file_target(
    target: Option<&str>,
    browser: bool,
) -> Result<Option<String>, ControlError> {
    if let Some(path) = target.filter(|t| browser && t.starts_with('/')) {
        return Ok(Some(agent_screen_model::launch::file_url(path)));
    }
    let Some(url) = target.filter(|t| t.starts_with("file://")) else {
        return Ok(None);
    };
    let path = ax::file_url_path(url)
        .ok_or_else(|| ControlError::invalid(format!("{url} isn't a file URL")))?;
    if !path.exists() {
        return Err(ControlError::not_found(format!(
            "no file at {}",
            path.display()
        )));
    }
    Ok((!browser).then(|| path.to_string_lossy().into_owned()))
}

pub(super) async fn launch_app(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = input_display(core, p, cx).await?;
    let super::wire::LaunchTargetParams {
        app: name,
        open: target,
    } = super::wire::launch_target_params(p)?;
    let start = Start::parse(p)?;
    let launched = launch(core, id, &name, target.as_deref(), &start, cx).await?;
    // The window's App Note (ADR 0037), shown once per session.
    let window_pid = launched.window.as_ref().map(|w| w.target.pid);
    let bundle = match window_pid {
        Some(pid) => off(cx, move || app::bundle_id(pid)).await,
        None => None,
    };
    let mut reply = match launched.window {
        Some(w) => json!({
            "window": in_shot(w.json(), display_scale(core, id, cx)),
            "wasRunning": launched.was_running,
            "reason": launched.reason,
        }),
        None => json!({ "wasRunning": launched.was_running, "reason": launched.reason }),
    };
    if let Some(tab) = launched.tab {
        reply["tabClosed"] = json!(tab.closed);
        reply["tabOnAgentDisplay"] = json!(tab.display.is_some());
    }
    if launched.shared {
        reply["shared"] = json!(true);
    }
    if !launched.windows_on.is_empty() {
        reply["windowsOn"] = launched
            .windows_on
            .iter()
            .map(|(label, holder)| json!({ "display": label, "holder": holder.tag() }))
            .collect();
    }
    if let Some(bundle) = &bundle {
        reply["bundleId"] = json!(bundle);
    }
    if let Some(note) = crate::app_notes::reply_value(bundle.as_deref()) {
        reply["appNote"] = note;
    }
    if let Some(turn) = &launched.turns {
        reply["turns"] = window_turn::value(std::slice::from_ref(turn));
    }
    // The app this display started, which the MCP server hands to
    // the session's next display if this app quits.
    if let Some(pid) = launched.pid.filter(|pid| {
        core.read_with(cx, |c, _| {
            c.displays.get(id).is_some_and(|d| d.started.contains(pid))
        })
    }) {
        reply["pid"] = json!(pid);
    }
    Ok(reply)
}
