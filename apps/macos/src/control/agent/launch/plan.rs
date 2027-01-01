//! Launch arguments, browser instance selection, and window placement.

use super::{AgentsInstance, Start};

use super::super::Args;
use super::Launched;
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, ax, cg, devtools, windows};
use crate::model::DisplayId;
use agent_screen_model::agent_browser::{Plan, without_debugging_port};
use gpui::{AsyncApp, Entity};
use std::time::Duration;

impl Start {
    pub(in crate::control::agent) fn parse(p: &Args) -> Result<Self, ControlError> {
        let super::super::wire::LaunchProcessParams {
            arguments,
            environment,
        } = super::super::wire::launch_process_params(p)?;
        Ok(Self {
            arguments,
            environment,
            agents: None,
            shared_instance: false,
            reopen_only: None,
            reopen_pid: None,
        })
    }

    /// What `open` passes after `--args`. A document app that starts
    /// with nothing to open shows an Open panel, owned by a system service
    /// and left on the user's screen, instead of a window: ask for an
    /// untitled document. Only a starting app reads its arguments. Nor
    /// bring back windows from its last run, unsaved text included, which
    /// may be the user's. Given arguments, the app gets exactly those:
    /// Electron takes the first one that isn't a flag for its app folder.
    pub(super) fn open_arguments(&self) -> Vec<String> {
        let mut arguments = self.process_arguments();
        if self.arguments.is_empty() {
            arguments.extend(["-AppleWindowTabbingMode", "manual"].map(String::from));
        }
        arguments
    }

    pub(super) fn process_arguments(&self) -> Vec<String> {
        if self.arguments.is_empty() {
            [
                "-NSShowAppCentricOpenPanelInsteadOfUntitledFile",
                "NO",
                "-ApplePersistenceIgnoreState",
                "YES",
            ]
            .map(String::from)
            .to_vec()
        } else {
            self.arguments.clone()
        }
    }

    /// A running instance would ignore both: a new one starts.
    pub(super) fn new_instance(&self) -> bool {
        !self.arguments.is_empty() || !self.environment.is_empty()
    }

    /// The same start with `switches` ahead of the agent's arguments.
    pub(super) fn with_switches(&self, switches: Vec<String>) -> Self {
        Self {
            arguments: switches
                .into_iter()
                .chain(self.arguments.iter().cloned())
                .collect(),
            environment: self.environment.clone(),
            agents: None,
            shared_instance: false,
            reopen_only: None,
            reopen_pid: None,
        }
    }
}

/// How to start the browser at `path`: a Chromium browser the user already
/// runs gets the agents' instance (ADR 0022).
pub(in crate::control::agent) fn browser_plan(
    path: &std::path::Path,
    arguments: &[String],
) -> (Plan, Option<std::path::PathBuf>) {
    use agent_screen_model::agent_browser::plan;
    let profile = (devtools::is_chromium(path) && app::handles_web(path))
        .then(|| app::agent_browser_profile(path))
        .flatten();
    let Some(profile) = profile else {
        return (Plan::AsAsked, None);
    };
    let running: Vec<(i32, Vec<String>)> = devtools::piped_agents(&profile)
        .into_iter()
        .chain(
            app::running_pids(path)
                .into_iter()
                .map(|pid| (pid, app::arguments(pid).unwrap_or_default())),
        )
        .collect();
    let piped: Vec<i32> = running
        .iter()
        .map(|(pid, _)| *pid)
        .filter(|&pid| devtools::has_pipe(pid))
        .collect();
    let refused = refusal(path, &profile).is_some_and(|(_, known)| known);
    (
        plan(
            true,
            app::bundle_id_at(path)
                .is_some_and(|id| agent_screen_model::agent_browser::verified(&id)),
            arguments,
            &running,
            &piped,
            &profile,
            refused,
        ),
        Some(profile),
    )
}

/// The refusals file beside the agents' profile for the browser at `path`,
/// and whether it lists this version of the browser (ADR 0022).
pub(in crate::control::agent) fn refusal(
    path: &std::path::Path,
    profile: &std::path::Path,
) -> Option<(std::path::PathBuf, bool)> {
    use agent_screen_model::agent_browser::{REFUSALS, refuses};
    let file = profile.parent()?.join(REFUSALS);
    let record = fs_err::read_to_string(&file).unwrap_or_default();
    let known = refuses(
        &record,
        &app::bundle_id_at(path)?,
        &app::bundle_version_at(path).unwrap_or_default(),
    );
    Some((file, known))
}

/// Remember that the browser at `path` refused the agents' instance, so
/// later launches open in the user's process without trying again. The
/// profile folder goes to the Trash when this launch made it, since the
/// browser only wrote its first-run files there.
pub(in crate::control::agent) fn record_refusal(
    path: &std::path::Path,
    profile: &std::path::Path,
    made_profile: bool,
) {
    use agent_screen_model::agent_browser::{REFUSALS, with_refusal};
    if let (Some(dir), Some(id)) = (profile.parent(), app::bundle_id_at(path)) {
        let file = dir.join(REFUSALS);
        let version = app::bundle_version_at(path).unwrap_or_default();
        let record = fs_err::read_to_string(&file).unwrap_or_default();
        if let Err(e) = fs_err::write(&file, with_refusal(&record, &id, &version)) {
            tracing::warn!("launch: couldn't record that {id} refuses a second instance: {e}");
        }
    }
    if made_profile && profile.exists() {
        match app::trash(profile) {
            Ok(()) => tracing::info!(
                "launch: moved the unused profile {} to the Trash",
                profile.display()
            ),
            Err(e) => tracing::warn!(
                "launch: couldn't move {} to the Trash: {e}",
                profile.display()
            ),
        }
    }
}

/// Where the page the agents' instance's pipe opened for a launch went.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PageWindow {
    /// A new window, which Chromium gives a frame.
    New,
    /// A tab in a window it had open on this display, with a frame.
    Open,
    /// None: the browser keeps its pages in windows Chromium gives no
    /// frame for, as Dia does. The page goes into the agents' window on this
    /// display through its address field.
    Frameless,
}

/// Ask the agents' instance for a new window on the display at `bounds`,
/// showing `url` if given, through its DevTools pipe, which opens it
/// without activating the browser. The page's target, and whether it went
/// into a window that was open already, as Dia puts it, which then is on
/// this display. A tab in a window elsewhere, such as another agent's
/// display, is closed, and so is the launch.
pub(super) fn new_window_in(
    agents: &AgentsInstance,
    url: Option<&str>,
    bounds: crate::model::Rect,
) -> Result<(String, PageWindow), String> {
    use agent_screen_model::agent_browser::{TabLanding, tab_landing};
    let margin = agent_screen_model::launch::WINDOW_MARGIN;
    let channel = devtools::channel(agents.pid, Duration::from_secs(2)).ok_or_else(|| {
        format!(
            "(pid {}) doesn't answer on its pipe; call launch_app again",
            agents.pid
        )
    })?;
    match channel.new_window(url.unwrap_or("about:blank"), bounds.inset(margin, margin)) {
        Ok(devtools::NewPage::Window { target }) => Ok((target, PageWindow::New)),
        Ok(devtools::NewPage::Frameless) => Ok((String::new(), PageWindow::Frameless)),
        Ok(devtools::NewPage::Tab {
            target,
            bounds: window,
        }) => match tab_landing(window, bounds) {
            TabLanding::ThisDisplay => Ok((target, PageWindow::Open)),
            TabLanding::Elsewhere => {
                channel.close_target(&target);
                Err("opened the page as a tab in its window on another display, not in a new window, and the tab was closed; open the page in your window on this display with computer, or call launch_app again".into())
            }
        },
        Ok(devtools::NewPage::Unknown) => Err("didn't say where it opened the page".into()),
        Err(e) => Err(format!("made no window through its pipe: {e}")),
    }
}

/// The launch's window, fitted to display `id` through the agents'
/// instance's pipe when it reaches past the display.
pub(in crate::control::agent) async fn fit_agents_window(
    launched: Launched,
    id: DisplayId,
    allowed: crate::mac::catch::MoveGuard,
    cx: &AsyncApp,
) -> Launched {
    let Some(window) = launched.window.clone() else {
        return launched;
    };
    let display = cg::display_bounds(id);
    let size = (window.bounds.width, window.bounds.height);
    if !agent_screen_model::agent_browser::overflows(size, (display.width, display.height)) {
        return launched;
    }
    let (target, current) = (window.target, window.bounds);
    let margin = agent_screen_model::launch::WINDOW_MARGIN;
    let fitted = off(cx, move || {
        let set = devtools::channel(target.pid, Duration::from_secs(2))
            .is_some_and(|c| allowed() && c.fit_window(current, display.inset(margin, margin)));
        tracing::info!(
            "launch: window {} of the agents' instance was {}x{}, past the display; fitted through its pipe: {set}",
            target.window_id,
            size.0,
            size.1
        );
        std::thread::sleep(Duration::from_millis(300));
        windows::on_display(id).into_iter().find(|w| w.target == target)
    })
    .await;
    Launched {
        window: fitted.or(Some(window)),
        ..launched
    }
}

/// Whether a process of the browser at `path` runs on a profile other than
/// the agents', as the user's does.
pub(in crate::control::agent) async fn users_run(
    path: &std::path::Path,
    profile: &std::path::Path,
    cx: &AsyncApp,
) -> bool {
    let (path, profile) = (path.to_path_buf(), profile.to_path_buf());
    off(cx, move || {
        app::running_pids(&path).into_iter().any(|pid| {
            !app::arguments(pid)
                .is_some_and(|argv| agent_screen_model::agent_browser::is_agents(&argv, &profile))
        })
    })
    .await
}

/// Whether a process of the browser at `path` runs on the agents' profile.
pub(in crate::control::agent) async fn agents_run(
    path: &std::path::Path,
    profile: &std::path::Path,
    cx: &AsyncApp,
) -> bool {
    let (path, profile) = (path.to_path_buf(), profile.to_path_buf());
    off(cx, move || {
        app::processes_of(&path).into_iter().any(|pid| {
            app::arguments(pid)
                .is_some_and(|argv| agent_screen_model::agent_browser::is_agents(&argv, &profile))
        })
    })
    .await
}

pub(in crate::control::agent) async fn resolve_app(
    name: &str,
    cx: &mut AsyncApp,
) -> Result<std::path::PathBuf, ControlError> {
    use agent_screen_model::launch::AppLookupError;
    let asked = name.to_string();
    match off(cx, move || app::resolve_detailed(&asked)).await {
        Ok(path) => Ok(path),
        Err(AppLookupError::NotFound) => {
            let running = off(cx, app::names_running).await.join(", ");
            Err(ControlError::not_found(format!(
                "no app named {name}; give its bundle id, or the absolute path of its .app bundle if Launch Services doesn't list it, as for a build under /tmp. Running now: {running}"
            )))
        }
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

pub(super) async fn replace_pipeless(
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

pub(super) fn start_for(plan: Plan, has_profile: bool, start: &Start, name: &str) -> Start {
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
        Some(window) => Ok(Launched::placed(
            window,
            true,
            Some("already_running"),
            None,
        )),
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
pub(in crate::control::agent) fn file_target(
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

#[cfg(test)]
mod tests {
    use super::Start;

    #[test]
    fn only_default_launches_receive_appkit_preferences() {
        let start = Start::default();
        assert!(
            start
                .open_arguments()
                .windows(2)
                .any(|pair| pair == ["-AppleWindowTabbingMode", "manual"])
        );
        assert!(
            !start
                .process_arguments()
                .iter()
                .any(|arg| arg == "-AppleWindowTabbingMode")
        );
        let switches = vec!["--user-data-dir=/tmp/profile".to_owned()];
        assert_eq!(
            start.with_switches(switches.clone()).open_arguments(),
            switches
        );
    }
}
