//! Launch arguments, browser instance selection, and window placement.

use super::{AgentsInstance, Start};

use super::super::Args;
use super::Launched;
use crate::control::off;
use crate::control::server::ControlError;
use crate::mac::{app, cg, devtools, windows};
use crate::model::DisplayId;
use gpui::AsyncApp;
use serde_json::Value;
use std::time::Duration;

impl Start {
    pub(in crate::control::agent) fn parse(p: &Args) -> Result<Self, ControlError> {
        let arguments = match p.0.get("arguments") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(String::from)
                        .ok_or_else(|| ControlError::invalid("arguments are strings"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(ControlError::invalid("arguments is a list of strings")),
        };
        let environment = match p.0.get("environment") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Object(map)) => map
                .iter()
                .map(|(k, v)| {
                    v.as_str()
                        .map(|v| (k.clone(), v.to_string()))
                        .ok_or_else(|| ControlError::invalid("environment values are strings"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => {
                return Err(ControlError::invalid(
                    "environment maps variable names to strings",
                ));
            }
        };
        if environment
            .iter()
            .any(|(k, _)| k.is_empty() || k.contains('='))
        {
            return Err(ControlError::invalid(
                "environment names are non-empty, without =",
            ));
        }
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
) -> (
    agent_screen_model::agent_browser::Plan,
    Option<std::path::PathBuf>,
) {
    use agent_screen_model::agent_browser::{Plan, plan};
    let profile = (devtools::is_chromium(path) && app::handles_web(path))
        .then(|| app::agent_browser_profile(path))
        .flatten();
    let Some(profile) = profile else {
        return (Plan::AsAsked, None);
    };
    let running: Vec<(i32, Vec<String>)> = app::running_pids(path)
        .into_iter()
        .map(|pid| (pid, app::arguments(pid).unwrap_or_default()))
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
    use agent_screen_model::agent_browser::with_refusal;
    if let (Some((file, _)), Some(id)) = (refusal(path, profile), app::bundle_id_at(path)) {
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

/// Ask the agents' instance for a new window on the display at `bounds`,
/// showing `url` if given, through its DevTools pipe, which opens it
/// without activating the browser. The page's target, and whether it went
/// into a window that was open already, as Dia puts it, which then is on
/// this display. A tab in a window elsewhere, such as another agent's
/// display, is closed, and so is the launch.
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
            .is_some_and(|c| c.fit_window(current, display.inset(margin, margin)));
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
