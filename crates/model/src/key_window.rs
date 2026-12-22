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

    pub fn host(&self) -> Option<WindowTarget> {
        match self {
            Self::Window(w) => Some(w.host),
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

/// A remote-view window (such as `openAndSavePanelService.xpc`) paired with
/// an on-screen host window, carrying where that host sits (#696).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteWindow {
    pub remote_id: u32,
    pub host_id: u32,
    pub on_agent_display: bool,
    pub on_other_display: bool,
}

/// How a `KeyWindow::Elsewhere` refusal describes the focused window, keeping
/// an unlisted focused window ID distinct from Accessibility returning no focus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefusedWindow {
    Named(String),
    Untitled(u32),
    Unlisted(u32),
    Unknown,
}

impl RefusedWindow {
    /// Classify a `KeyWindow::Elsewhere(focused)` window using the matched
    /// on-screen window's title (`Some(title)` when listed, `None` when absent
    /// from the on-screen window list).
    pub fn classify(focused: Option<u32>, listed_title: Option<&str>) -> Self {
        match (focused, listed_title) {
            (Some(_), Some(title)) if !title.is_empty() => Self::Named(title.into()),
            (Some(id), Some(_)) => Self::Untitled(id),
            (Some(id), None) => Self::Unlisted(id),
            (None, _) => Self::Unknown,
        }
    }
}

/// Where keys posted to an out-of-process remote view go (#696).
///
/// Verifies the target panel's own host location first (failing closed when
/// missing), then checks the host app's focused window (failing closed when
/// unknown while any host window sits off this Agent Display or the host list
/// is empty), and finally resolves the remote service's focused window against
/// paired remote views and the host app's on-screen windows.
pub fn remote_key_window(
    target_remote_id: u32,
    host_window_id: u32,
    remote_focused: Option<u32>,
    host_focused: Option<u32>,
    host_windows: &[AppWindow],
    remote_views: &[RemoteWindow],
) -> KeyWindow {
    // 1. Target host location check: a vanished or unlisted target host fails
    // closed instead of being trusted as on this Agent Display.
    let target_host_location = host_windows
        .iter()
        .find(|w| w.id == host_window_id)
        .map(|w| (w.on_agent_display, w.on_other_display))
        .or_else(|| {
            remote_views
                .iter()
                .find(|r| r.remote_id == target_remote_id && r.host_id == host_window_id)
                .map(|r| (r.on_agent_display, r.on_other_display))
        });
    match target_host_location {
        Some((_, true)) => return KeyWindow::OtherSession(host_window_id),
        Some((false, _)) | None => return KeyWindow::Elsewhere(Some(host_window_id)),
        Some((true, false)) => {}
    }

    // 2. Host app focus check: fail closed if the host app focused a window on
    // another session's display, off Agent Displays, or unlisted. When host
    // focus is unknown (`None`), fail closed unless every listed host window is
    // confirmed on this Agent Display (and the list is non-empty).
    if let Some(hid) = host_focused {
        if let Some(w) = host_windows.iter().find(|w| w.id == hid) {
            if w.on_other_display {
                return KeyWindow::OtherSession(hid);
            }
            if !w.on_agent_display {
                return KeyWindow::Elsewhere(Some(hid));
            }
        } else if hid != host_window_id {
            return KeyWindow::Elsewhere(Some(hid));
        }
    } else {
        if host_windows.is_empty() || host_windows.iter().any(|w| !w.on_agent_display) {
            return KeyWindow::Elsewhere(None);
        }
        if let Some(other) = host_windows.iter().find(|w| w.on_other_display) {
            return KeyWindow::OtherSession(other.id);
        }
    }

    // 3. Remote view focus check.
    match remote_focused {
        Some(rid) if rid == target_remote_id => KeyWindow::Target,
        Some(rid) => {
            if let Some(view) = remote_views.iter().find(|r| r.remote_id == rid) {
                if view.on_other_display {
                    KeyWindow::OtherSession(view.host_id)
                } else if view.on_agent_display {
                    KeyWindow::AgentDisplay
                } else {
                    KeyWindow::Elsewhere(Some(view.host_id))
                }
            } else if let Some(host_w) = host_windows.iter().find(|w| w.id == rid) {
                if host_w.on_other_display {
                    KeyWindow::OtherSession(rid)
                } else if host_w.on_agent_display {
                    KeyWindow::AgentDisplay
                } else {
                    KeyWindow::Elsewhere(Some(rid))
                }
            } else {
                KeyWindow::Elsewhere(Some(rid))
            }
        }
        None => {
            if remote_views.is_empty() || remote_views.iter().any(|r| !r.on_agent_display) {
                KeyWindow::Elsewhere(None)
            } else if let Some(other) = remote_views.iter().find(|r| r.on_other_display) {
                KeyWindow::OtherSession(other.host_id)
            } else {
                KeyWindow::AgentDisplay
            }
        }
    }
}

/// Whether the next character or key press in a posted stream or discrete key
/// call may go out (#696).
///
/// Stops immediately when a background app (or remote panel host) comes to the
/// front mid-stream. Whenever the target app (or remote panel host) is already
/// frontmost (`is_front_now`, including when `front_at_start` was true on an
/// Agent Display sheet), calls `revalidate_focus` right before posting so a
/// switch to a user window or unreadable focus stops immediately instead of
/// leaking keys to the user's window.
pub fn stream_key_allowed(
    front_at_start: bool,
    is_front_now: bool,
    revalidate_focus: impl FnOnce() -> bool,
) -> bool {
    if !front_at_start && is_front_now {
        return false;
    }
    if is_front_now {
        return revalidate_focus();
    }
    true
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

    #[test]
    fn remote_panel_subsheet_focused_on_same_agent_display_is_safe() {
        let host_windows = [
            AppWindow {
                id: 49295,
                on_agent_display: true,
                on_other_display: false,
            },
            AppWindow {
                id: 49301,
                on_agent_display: true,
                on_other_display: false,
            },
            USER,
        ];
        let remote_views = [
            RemoteWindow {
                remote_id: 8440,
                host_id: 49295,
                on_agent_display: true,
                on_other_display: false,
            },
            RemoteWindow {
                remote_id: 8441,
                host_id: 49301,
                on_agent_display: true,
                on_other_display: false,
            },
        ];
        let reach = remote_key_window(
            8440,
            49295,
            Some(8441),
            Some(49301),
            &host_windows,
            &remote_views,
        );
        assert_eq!(reach, KeyWindow::AgentDisplay);
        assert!(reach.safe());
    }

    #[test]
    fn remote_panel_when_host_app_focuses_user_window_refuses() {
        let host_windows = [
            AppWindow {
                id: 49295,
                on_agent_display: true,
                on_other_display: false,
            },
            USER,
        ];
        let remote_views = [RemoteWindow {
            remote_id: 8440,
            host_id: 49295,
            on_agent_display: true,
            on_other_display: false,
        }];
        let reach = remote_key_window(
            8440,
            49295,
            Some(8440),
            Some(USER.id),
            &host_windows,
            &remote_views,
        );
        assert_eq!(reach, KeyWindow::Elsewhere(Some(USER.id)));
        assert!(!reach.safe());
    }

    #[test]
    fn unlisted_focused_id_distinguished_from_unknown_focus() {
        assert_eq!(
            RefusedWindow::classify(Some(49301), None),
            RefusedWindow::Unlisted(49301)
        );
        assert_eq!(RefusedWindow::classify(None, None), RefusedWindow::Unknown);
        assert_eq!(
            RefusedWindow::classify(Some(10), Some("Notes")),
            RefusedWindow::Named("Notes".into())
        );
        assert_eq!(
            RefusedWindow::classify(Some(10), Some("")),
            RefusedWindow::Untitled(10)
        );
    }

    #[test]
    fn remote_panel_edge_cases_fail_closed_for_other_session_unlisted_and_unknown() {
        let host_on_this = AppWindow {
            id: 49295,
            on_agent_display: true,
            on_other_display: false,
        };
        let host_on_other = AppWindow {
            id: 50000,
            on_agent_display: true,
            on_other_display: true,
        };
        let remote_on_this = RemoteWindow {
            remote_id: 8440,
            host_id: 49295,
            on_agent_display: true,
            on_other_display: false,
        };
        let remote_on_other = RemoteWindow {
            remote_id: 8442,
            host_id: 50000,
            on_agent_display: true,
            on_other_display: true,
        };

        // Focused remote sub-sheet on another session's display -> OtherSession.
        assert_eq!(
            remote_key_window(
                8440,
                49295,
                Some(8442),
                None,
                &[host_on_this, host_on_other],
                &[remote_on_this, remote_on_other],
            ),
            KeyWindow::OtherSession(50000)
        );

        // Unlisted remote focused ID -> Elsewhere(Some(id)), never safe.
        assert_eq!(
            remote_key_window(
                8440,
                49295,
                Some(99999),
                Some(49295),
                &[host_on_this, USER],
                &[remote_on_this],
            ),
            KeyWindow::Elsewhere(Some(99999))
        );

        // Both XPC and host focus unknown while a user window exists -> Elsewhere(None).
        assert_eq!(
            remote_key_window(
                8440,
                49295,
                None,
                None,
                &[host_on_this, USER],
                &[remote_on_this],
            ),
            KeyWindow::Elsewhere(None)
        );

        // XPC focus unknown, host explicitly confirms Agent Display sheet focus,
        // and all remote views sit on this Agent Display -> AgentDisplay.
        let sheet_on_this = AppWindow {
            id: 49301,
            on_agent_display: true,
            on_other_display: false,
        };
        assert_eq!(
            remote_key_window(
                8440,
                49295,
                None,
                Some(49301),
                &[host_on_this, sheet_on_this, USER],
                &[remote_on_this],
            ),
            KeyWindow::AgentDisplay
        );
    }

    #[test]
    fn remote_panel_refuses_unknown_host_focus_when_user_window_exists() {
        let host_on_this = AppWindow {
            id: 49295,
            on_agent_display: true,
            on_other_display: false,
        };
        let sheet_on_this = AppWindow {
            id: 49301,
            on_agent_display: true,
            on_other_display: false,
        };
        let remote_on_this = RemoteWindow {
            remote_id: 8440,
            host_id: 49295,
            on_agent_display: true,
            on_other_display: false,
        };
        let subsheet_on_this = RemoteWindow {
            remote_id: 8441,
            host_id: 49301,
            on_agent_display: true,
            on_other_display: false,
        };

        // Even when the remote XPC process reports the target panel or its
        // sub-sheet as focused, unknown host focus fails closed while the host
        // app has a user window off Agent Displays.
        let reach_target = remote_key_window(
            8440,
            49295,
            Some(8440),
            None,
            &[host_on_this, USER],
            &[remote_on_this],
        );
        assert_eq!(reach_target, KeyWindow::Elsewhere(None));
        assert!(!reach_target.safe());

        let reach_subsheet = remote_key_window(
            8440,
            49295,
            Some(8441),
            None,
            &[host_on_this, sheet_on_this, USER],
            &[remote_on_this, subsheet_on_this],
        );
        assert_eq!(reach_subsheet, KeyWindow::Elsewhere(None));
        assert!(!reach_subsheet.safe());

        // Empty host window list with unknown host focus also fails closed.
        assert_eq!(
            remote_key_window(8440, 49295, Some(8440), None, &[], &[remote_on_this]),
            KeyWindow::Elsewhere(None)
        );

        // Unknown host focus is only safe when every listed host window sits on
        // this Agent Display.
        assert_eq!(
            remote_key_window(
                8440,
                49295,
                Some(8440),
                None,
                &[host_on_this],
                &[remote_on_this],
            ),
            KeyWindow::Target
        );
    }

    #[test]
    fn remote_panel_refuses_missing_target_location() {
        let sheet_on_this = AppWindow {
            id: 49301,
            on_agent_display: true,
            on_other_display: false,
        };

        // Missing target host location fails closed even when both remote and
        // host report matching IDs.
        let reach_empty = remote_key_window(8440, 49295, Some(8440), Some(49295), &[], &[]);
        assert_eq!(reach_empty, KeyWindow::Elsewhere(Some(49295)));
        assert!(!reach_empty.safe());

        // Another host window on this display does not authorize a vanished
        // target host.
        let reach_missing =
            remote_key_window(8440, 49295, Some(8440), Some(49301), &[sheet_on_this], &[]);
        assert_eq!(reach_missing, KeyWindow::Elsewhere(Some(49295)));
        assert!(!reach_missing.safe());
    }

    #[test]
    fn remote_stream_stays_open_on_agent_sheet_and_stops_on_user_window_switch() {
        let host_on_this = AppWindow {
            id: 49295,
            on_agent_display: true,
            on_other_display: false,
        };
        let sheet_on_this = AppWindow {
            id: 49301,
            on_agent_display: true,
            on_other_display: false,
        };
        let remote_on_this = RemoteWindow {
            remote_id: 8440,
            host_id: 49295,
            on_agent_display: true,
            on_other_display: false,
        };
        let subsheet_on_this = RemoteWindow {
            remote_id: 8441,
            host_id: 49301,
            on_agent_display: true,
            on_other_display: false,
        };
        let host_windows = [host_on_this, sheet_on_this, USER];
        let remote_views = [remote_on_this, subsheet_on_this];

        // (a) Frontmost host staying focused on Agent Display Go-to-Folder
        // sheet sends every key in the stream.
        let mut sent = 0;
        for _ in 0..4 {
            assert!(stream_key_allowed(true, true, || {
                remote_key_window(
                    8440,
                    49295,
                    Some(8441),
                    Some(49301),
                    &host_windows,
                    &remote_views,
                )
                .safe()
            }));
            sent += 1;
        }
        assert_eq!(sent, 4);

        // (b) Frontmost host switching mid-stream to the user's window (or
        // losing readable host focus) stops immediately before the next key.
        let focus_sequence = [
            (Some(8441), Some(49301)),
            (Some(8441), Some(49301)),
            (Some(8441), Some(USER.id)),
            (Some(8441), Some(49301)),
        ];
        let mut sent_before_switch = 0;
        for (remote_f, host_f) in focus_sequence {
            if !stream_key_allowed(true, true, || {
                remote_key_window(8440, 49295, remote_f, host_f, &host_windows, &remote_views)
                    .safe()
            }) {
                break;
            }
            sent_before_switch += 1;
        }
        assert_eq!(sent_before_switch, 2);

        // Unreadable host focus mid-stream while a user window exists also stops.
        assert!(!stream_key_allowed(true, true, || {
            remote_key_window(8440, 49295, Some(8441), None, &host_windows, &remote_views).safe()
        }));

        // Same-app frontmost discrete key also stops immediately if focus moved
        // to the user's window before posting.
        assert!(!stream_key_allowed(true, true, || {
            key_window(AGENT.id, Some(USER.id), &[AGENT, USER]).safe()
        }));

        // Background host coming to front stops immediately without revalidating.
        let mut revalidated = false;
        assert!(!stream_key_allowed(false, true, || {
            revalidated = true;
            true
        }));
        assert!(!revalidated);

        // Background app staying in background skips revalidation.
        assert!(stream_key_allowed(false, false, || {
            revalidated = true;
            false
        }));
        assert!(!revalidated);
    }
}
