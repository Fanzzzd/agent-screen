//! Resolves app launches, browser profiles, and their control replies.

pub(super) mod coordinator;
mod execute;
mod find_ours;
mod first_window;
mod hidden_recovery;
mod late_document;
mod open_window;
mod own_window;
pub(super) mod plan;
mod reply;
pub(super) mod running;
mod settle;
mod shared_retry;
pub(super) mod watch;

#[cfg(test)]
mod coordinator_tests;

use self::coordinator::{claim_launch_ticket, launch_move_guard, settle_launch_ticket};
use self::execute::launch_now;
pub(super) use self::plan::file_target;
use self::plan::{
    PageWindow, already_running, browser_plan, fit_agents_window, replace_pipeless, resolve_app,
    start_for,
};
use self::reply::build_launch_reply;
use self::running::OpenOutcome;
use self::shared_retry::SharedRetry;
use super::Args;
use super::displays::lifetime::input_display;
use super::windows::reopen::{ReopenCascade, ReopenWatchGuard};
use super::windows::strays::Holders;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, ax, devtools, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::agent_browser::Plan;
use agent_screen_model::launch::{
    LaunchId, LaunchMode, LaunchOutcomeKind, UnsupportedReason, UserIntervention,
};
use agent_screen_model::placement::Holder;
use agent_screen_model::window_turn;
use gpui::{AsyncApp, Entity};
use serde_json::Value;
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
    launch_id: LaunchId,
    display_lifetime: u64,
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

/// An Agent Display holding window(s) of a running app when none of its
/// movable windows is on the user's screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AwayDisplay {
    pub(super) label: String,
    pub(super) holder: Holder,
    /// True when every layer-0 window of the app on this display is an
    /// out-of-process hosted open/save panel (`Fit::Exact`, #694) that
    /// `place_window` cannot move.
    pub(super) hosted_panels_only: bool,
}

/// Where app `pid`'s document windows are when none is on the user's
/// screen: each Agent Display that has one, labelled, with who has it, as
/// the session of display `id` sees them. Empty when a movable document
/// window is on the user's screen or it has none on screen.
async fn windows_away(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    cx: &mut AsyncApp,
) -> Vec<AwayDisplay> {
    let holders = core.read_with(cx, |c, _| Holders::of(c, id));
    off(cx, move || {
        let hosted_panels = windows::hosted_panel_ids();
        let windows: Vec<windows::Window> = windows::all()
            .into_iter()
            .filter(|w| w.target.pid == pid && w.layer == 0)
            .collect();
        if windows.iter().any(|w| {
            !hosted_panels.contains(&w.target.window_id)
                && windows::display_role(w).accepts_window_request()
        }) {
            return Vec::new();
        }
        let mut away: Vec<AwayDisplay> = Vec::new();
        for w in &windows {
            if windows::display_role(w).accepts_window_request() {
                continue;
            }
            let hosted = hosted_panels.contains(&w.target.window_id);
            let (holder, label) = holders.at_named(w.target.window_id, &w.bounds);
            let label = label.unwrap_or_else(|| "another display".into());
            if let Some(existing) = away.iter_mut().find(|d| d.label == label) {
                existing.hosted_panels_only &= hosted;
            } else {
                away.push(AwayDisplay {
                    label,
                    holder,
                    hosted_panels_only: hosted,
                });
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
        let hosted_panels = windows::hosted_panel_ids();
        holders
            .into_iter()
            .flat_map(|o| {
                let hosted_panels = &hosted_panels;
                windows::on_display(o)
                    .into_iter()
                    .filter(move |w| {
                        w.target.pid == pid
                            && w.layer == 0
                            && !hosted_panels.contains(&w.target.window_id)
                    })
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
    /// Typed Launch Coordinator outcome for this launch attempt.
    pub(super) outcome: LaunchOutcomeKind,
    /// Monotonic coordinator ticket identifier, when registered.
    pub(super) launch_id: Option<LaunchId>,
    /// True when background late-window correlation remains active under ADR 0007.
    pub(super) pending_late_window: bool,
    /// Specific user intervention when `outcome == LaunchOutcomeKind::UserIntervened`.
    pub(super) intervention: Option<UserIntervention>,
    /// The process, when this launch started it.
    pid: Option<i32>,
    /// The window opened in the user's own process of a browser that
    /// refuses the agents' instance (ADR 0022).
    shared: bool,
    /// The running app's window another live Agent Session holds, when
    /// the launch opened none for that reason.
    turns: Option<window_turn::Entry>,
    tab: Option<crate::mac::catch::BlockedTab>,
    /// When the launch opened none and none of the running app's movable
    /// windows is on the user's screen: the Agent Displays its windows are on,
    /// with who has each, so the reply doesn't send the agent to the user's
    /// screen.
    windows_on: Vec<AwayDisplay>,
}

impl Launched {
    pub(super) fn without_window(was_running: bool, reason: &'static str) -> Self {
        Self::with_outcome(
            was_running,
            LaunchOutcomeKind::from_legacy_reply(false, Some(reason)),
            Some(reason),
        )
    }

    pub(super) fn with_outcome(
        was_running: bool,
        outcome: LaunchOutcomeKind,
        reason: Option<&'static str>,
    ) -> Self {
        Self {
            window: None,
            was_running,
            reason,
            outcome,
            launch_id: None,
            pending_late_window: false,
            intervention: None,
            pid: None,
            shared: false,
            turns: None,
            tab: None,
            windows_on: Vec::new(),
        }
    }

    pub(super) fn user_intervened(was_running: bool, intervention: UserIntervention) -> Self {
        Self {
            intervention: Some(intervention),
            ..Self::with_outcome(
                was_running,
                LaunchOutcomeKind::UserIntervened,
                Some("user_intervened"),
            )
        }
    }

    pub(super) fn placed(
        window: windows::Window,
        was_running: bool,
        reason: Option<&'static str>,
        pid: Option<i32>,
    ) -> Self {
        Self {
            window: Some(window),
            was_running,
            reason,
            outcome: LaunchOutcomeKind::Launched,
            launch_id: None,
            pending_late_window: false,
            intervention: None,
            pid,
            shared: false,
            turns: None,
            tab: None,
            windows_on: Vec::new(),
        }
    }
}

/// `lifetime` is the display's as the call began: finding the app takes a
/// while, and the display may end and come back as another one meanwhile.
pub(super) async fn launch(
    core: &Entity<Core>,
    (id, lifetime): (DisplayId, Option<u64>),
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
    let initial_mode = if start.reopen_only.is_some() || start.reopen_pid.is_some() {
        LaunchMode::Reopen {
            only_window: start.reopen_only,
        }
    } else {
        LaunchMode::Pending
    };
    let bundle_id = off(cx, {
        let path = path.clone();
        move || app::bundle_id_at(&path)
    })
    .await;
    let mut ticket = claim_launch_ticket(
        core,
        (id, lifetime),
        name,
        &path,
        bundle_id,
        target,
        start.new_instance(),
        initial_mode,
        cx,
    )
    .await?;
    // A catch kept on this app would race the launch's own for its window:
    // on every process of it, since the user's browser and the agents'
    // instance run from one bundle.
    let pids = off(cx, {
        let path = path.clone();
        move || app::processes_of(&path)
    })
    .await;
    ticket.set_paused_pids(pids.clone());
    core.update(cx, |c, _| c.pause_kept_catches(&pids, true));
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
        Err(err) => return settle_launch_ticket(core, ticket, Err(err), cx),
    };
    let result = run_planned_launch(
        PlannedLaunch {
            core,
            launch_id: ticket.id,
            display_lifetime: ticket.display_lifetime,
            id,
            name,
            path: &path,
            target,
            asked: start,
            plan,
            profile: profile.as_deref(),
        },
        cx,
    )
    .await;
    settle_launch_ticket(core, ticket, result, cx)
}

struct PlannedLaunch<'a> {
    core: &'a Entity<Core>,
    launch_id: LaunchId,
    display_lifetime: u64,
    id: DisplayId,
    name: &'a str,
    path: &'a std::path::Path,
    target: Option<&'a str>,
    asked: &'a Start,
    plan: Plan,
    profile: Option<&'a std::path::Path>,
}

async fn run_planned_launch(
    p: PlannedLaunch<'_>,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let shared = p.plan == Plan::Shared;
    if shared && no_shared_fallback_for_tests() {
        let msg = format!(
            "{} would open in the user's own process, and the shared fallback is off for this test",
            p.name
        );
        p.core.update(cx, |c, _| {
            c.update_launches(|launches, now_ms| {
                let _ = launches
                    .finish_unsupported(p.launch_id, UnsupportedReason::Other(msg.clone()), now_ms)
                    .ok();
            });
        });
        return Err(ControlError::failed(msg));
    }
    let starting = matches!(p.plan, Plan::Start(_));
    let made_profile =
        p.profile.is_some_and(std::path::Path::exists).eq(&false) && p.profile.is_some();
    let start = start_for(p.plan, p.profile.is_some(), p.asked, p.name);
    let result = match &start.agents {
        Some(agents) if start.new_instance() => {
            p.core.update(cx, |c, _| {
                c.update_launches(|launches, now_ms| {
                    let _ = launches
                        .finish_unsupported(
                            p.launch_id,
                            UnsupportedReason::AgentsInstanceWithArgs,
                            now_ms,
                        )
                        .ok();
                });
            });
            Err(ControlError::failed(format!(
                "the agents' own {} already runs (pid {}), separate from the user's, and arguments and environment apply only when it starts. Call launch_app without them for a new window in it, or pass --user-data-dir with another folder for a separate instance",
                p.name, agents.pid
            )))
        }
        _ => {
            launch_now(
                p.core,
                p.launch_id,
                p.display_lifetime,
                p.id,
                p.name,
                p.path,
                p.target,
                &start,
                cx,
            )
            .await
        }
    };
    let (result, shared) = SharedRetry {
        core: p.core,
        launch_id: p.launch_id,
        display_lifetime: p.display_lifetime,
        id: p.id,
        name: p.name,
        path: p.path,
        target: p.target,
        asked: p.asked,
        profile: p.profile,
        made_profile,
        starting,
    }
    .run(result, shared, cx)
    .await;
    let result = result.map(|l| Launched { shared, ..l });
    let agents_window = starting || start.agents.is_some();
    match result {
        Ok(l) if agents_window && !shared => {
            let allowed =
                launch_move_guard(p.core, p.launch_id, p.id, p.display_lifetime, None, cx);
            Ok(fit_agents_window(l, p.id, allowed, cx).await)
        }
        other => other,
    }
}

pub(super) async fn launch_app(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    if let Some(app) = super::wire::own_window_of(p) {
        return own_window::find(core, p, &app, cx).await;
    }
    let id = input_display(core, p, cx).await?;
    let lifetime = core.read_with(cx, |c, _| c.displays.live_generation(id));
    let super::wire::LaunchTargetParams {
        app: name,
        open: target,
    } = super::wire::launch_target_params(p)?;
    let start = Start::parse(p)?;
    let launched = launch(core, (id, lifetime), &name, target.as_deref(), &start, cx).await?;
    // The window's App Note (ADR 0037), shown once per session.
    let window_pid = launched.window.as_ref().map(|w| w.target.pid);
    let bundle = match window_pid {
        Some(pid) => off(cx, move || app::bundle_id(pid)).await,
        None => None,
    };
    Ok(build_launch_reply(
        core,
        id,
        launched,
        bundle.as_deref(),
        cx,
    ))
}
