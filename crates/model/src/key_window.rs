//! Whether keys posted to an app reach the agent's window (#120). An app
//! sends every key it gets to its key window, whichever that is, so keys
//! meant for the agent's window reach the user's when one of theirs in the
//! same app has key focus. The app's focused window, as Accessibility
//! reports it, is checked before any key goes out.

use crate::model::WindowTarget;
use alloc::string::String;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyTarget {
    pub target: WindowTarget,
    pub host: WindowTarget,
    pub app: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    Left,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lost {
    pub window: KeyTarget,
    pub reason: Loss,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    Never,
    Window(KeyTarget),
    Lost(Lost),
}

impl Focus {
    pub fn target(&self) -> Option<WindowTarget> {
        match self {
            Self::Window(w) => Some(w.target),
            Self::Never | Self::Lost(_) => None,
        }
    }

    pub fn forget_target(&mut self, target: WindowTarget) {
        if let Self::Window(w) = self
            && (w.host == target || w.target == target)
        {
            *self = Self::Lost(Lost {
                window: w.clone(),
                reason: Loss::Left,
            });
        }
    }
}

/// `current` includes a newly opened window of the focused app.
/// `documents` lists this display's layer-zero windows front to back by host pid.
pub fn keys_fallback<T>(
    focus: &Focus,
    current: Option<T>,
    elsewhere: bool,
    mut documents: impl Iterator<Item = (i32, T)>,
) -> Result<Option<T>, Lost> {
    let window = match focus {
        Focus::Never => return Ok(documents.next().map(|(_, w)| w)),
        Focus::Lost(lost) => return Err(lost.clone()),
        Focus::Window(w) => w,
    };
    if current.is_some() {
        return Ok(current);
    }
    if !elsewhere && let Some((_, sibling)) = documents.find(|(pid, _)| *pid == window.host.pid) {
        return Ok(Some(sibling));
    }
    Err(Lost {
        window: window.clone(),
        reason: if elsewhere { Loss::Left } else { Loss::Closed },
    })
}

/// One of the app's windows, as the window list shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppWindow {
    pub id: u32,
    /// On one of Agent Screen's displays, not one of the user's screens.
    pub on_agent_display: bool,
    /// On an Agent Display other than the target window's: another
    /// session's (ADR 0030, App Turn).
    pub on_other_display: bool,
}

/// Where keys posted to the app go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyWindow {
    /// The agent's window has key focus.
    Target,
    /// Another window on the target's display has it, or Accessibility
    /// doesn't say while every window of the app is on an Agent Display:
    /// the keys stay off the user's screens.
    AgentDisplay,
    /// A window on another Agent Display has it, another session's: the
    /// keys would reach that session's window. Not safe.
    OtherSession(u32),
    /// A window off the Agent Displays has it, maybe the user's, or
    /// Accessibility doesn't say while the app has such a window: no key
    /// may go out. The window, when known.
    Elsewhere(Option<u32>),
}

impl KeyWindow {
    pub fn safe(self) -> bool {
        !matches!(self, Self::Elsewhere(_) | Self::OtherSession(_))
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;

    fn focused(pid: i32) -> Focus {
        Focus::Window(KeyTarget {
            target: WindowTarget { pid, window_id: 1 },
            host: WindowTarget {
                pid: 10,
                window_id: 2,
            },
            app: "TextEdit".into(),
            title: "a.txt".into(),
        })
    }

    const DOCS: [(i32, u32); 2] = [(20, 3), (10, 4)];

    #[test]
    fn only_initial_focus_picks_the_topmost_app() {
        assert_eq!(
            keys_fallback(&Focus::Never, None, false, DOCS.into_iter()),
            Ok(Some(3))
        );
        assert_eq!(
            keys_fallback(&focused(10), Some(1), false, DOCS.into_iter()),
            Ok(Some(1))
        );
    }

    #[test]
    fn a_window_elsewhere_never_falls_back_even_to_its_sibling() {
        assert_eq!(
            keys_fallback(&focused(10), None, true, DOCS.into_iter())
                .unwrap_err()
                .reason,
            Loss::Left
        );
    }

    #[test]
    fn a_closed_document_or_remote_panel_returns_to_its_host() {
        for pid in [10, 99] {
            assert_eq!(
                keys_fallback(&focused(pid), None, false, DOCS.into_iter()),
                Ok(Some(4))
            );
        }
    }

    #[test]
    fn another_app_cannot_replace_a_closed_window() {
        assert_eq!(
            keys_fallback(&focused(10), None, false, [(20, 3)].into_iter())
                .unwrap_err()
                .reason,
            Loss::Closed
        );
    }

    #[test]
    fn taking_back_the_host_invalidates_the_panel() {
        let mut focus = focused(99);
        focus.forget_target(WindowTarget {
            pid: 10,
            window_id: 2,
        });
        assert_eq!(
            keys_fallback(&focus, None, false, DOCS.into_iter())
                .unwrap_err()
                .reason,
            Loss::Left
        );
    }
}

/// Where keys go with `focused` the app's focused window, for keys meant
/// for window `target`. A focused window missing from `windows` is hidden
/// or minimized, so it can't be shown to be on an Agent Display.
pub fn key_window(target: u32, focused: Option<u32>, windows: &[AppWindow]) -> KeyWindow {
    match focused {
        Some(id) if id == target => KeyWindow::Target,
        Some(id) if windows.iter().any(|w| w.id == id && w.on_other_display) => {
            KeyWindow::OtherSession(id)
        }
        Some(id) if windows.iter().any(|w| w.id == id && w.on_agent_display) => {
            KeyWindow::AgentDisplay
        }
        Some(id) => KeyWindow::Elsewhere(Some(id)),
        None if windows.iter().all(|w| w.on_agent_display) => KeyWindow::AgentDisplay,
        None => KeyWindow::Elsewhere(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: AppWindow = AppWindow {
        id: 1,
        on_agent_display: true,
        on_other_display: false,
    };
    const OTHER_AGENT: AppWindow = AppWindow {
        id: 2,
        on_agent_display: true,
        on_other_display: false,
    };
    const USER: AppWindow = AppWindow {
        id: 3,
        on_agent_display: false,
        on_other_display: false,
    };

    #[test]
    fn the_agents_window_focused_takes_the_keys() {
        assert_eq!(key_window(1, Some(1), &[AGENT, USER]), KeyWindow::Target);
    }

    #[test]
    fn the_users_window_focused_refuses_them() {
        let reach = key_window(1, Some(3), &[AGENT, USER]);
        assert_eq!(reach, KeyWindow::Elsewhere(Some(3)));
        assert!(!reach.safe());
    }

    #[test]
    fn a_focused_window_not_listed_may_be_the_users() {
        assert_eq!(
            key_window(1, Some(9), &[AGENT]),
            KeyWindow::Elsewhere(Some(9))
        );
    }

    #[test]
    fn another_window_on_the_same_display_keeps_them_off_the_users_screens() {
        let reach = key_window(1, Some(2), &[AGENT, OTHER_AGENT, USER]);
        assert_eq!(reach, KeyWindow::AgentDisplay);
        assert!(reach.safe());
    }

    #[test]
    fn unknown_focus_is_safe_only_with_no_window_elsewhere() {
        assert_eq!(
            key_window(1, None, &[AGENT, OTHER_AGENT]),
            KeyWindow::AgentDisplay
        );
        assert_eq!(
            key_window(1, None, &[AGENT, USER]),
            KeyWindow::Elsewhere(None)
        );
    }
}
