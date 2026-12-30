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
    /// Another window of the app keeps the keyboard.
    Sibling,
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
    /// the keys stay off the user's screens. The window, when known.
    AgentDisplay(Option<u32>),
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
                    KeyWindow::AgentDisplay(Some(rid))
                } else {
                    KeyWindow::Elsewhere(Some(view.host_id))
                }
            } else if let Some(host_w) = host_windows.iter().find(|w| w.id == rid) {
                if host_w.on_other_display {
                    KeyWindow::OtherSession(rid)
                } else if host_w.on_agent_display {
                    KeyWindow::AgentDisplay(Some(rid))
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
                KeyWindow::AgentDisplay(None)
            }
        }
    }
}

/// Foreground state authorized by `keys_gate` for a posted key call (#696).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostGate {
    /// Target app and remote host were in the background when gated: any
    /// transition to frontmost before or during delivery stops immediately so
    /// the caller re-gates instead of self-promoting to frontmost.
    Background,
    /// Target app (or remote host) was already frontmost when gated for a
    /// stream (`Front::TargetFocused`): revalidate live focus (and, for remote
    /// panels, verify no off-display user window appeared) before each key.
    FrontStream,
    /// Target app (or remote host) was already frontmost on an Agent Display
    /// window/sheet while also having a user window
    /// (`Front::AgentDisplayFocused`), authorized for a single discrete key
    /// only: revalidate live focus before posting.
    FrontDiscrete,
}

/// Whether the next character or key press in a posted stream or discrete key
/// call may go out (#696).
///
/// Stops immediately when a background-gated app (or remote panel host) becomes
/// frontmost before the worker starts or mid-stream, without self-promoting.
/// Whenever `gate` authorized frontmost delivery and the app/host is still
/// frontmost (`is_front_now`), calls `revalidate_focus` right before posting so
/// a switch to a user window or unreadable focus stops immediately.
pub fn stream_key_allowed(
    gate: PostGate,
    is_front_now: bool,
    revalidate_focus: impl FnOnce() -> bool,
) -> bool {
    match (gate, is_front_now) {
        (PostGate::Background, false) => true,
        (PostGate::Background, true) => false,
        (PostGate::FrontStream | PostGate::FrontDiscrete, false) => true,
        (PostGate::FrontStream | PostGate::FrontDiscrete, true) => revalidate_focus(),
    }
}

/// Whether a live remote-panel revalidation still satisfies `gate` (#696).
///
/// For `PostGate::FrontStream` (`Front::TargetFocused` on a hosted panel), any
/// host window appearing off Agent Displays invalidates stream posting so the
/// caller re-gates through Accessibility; for `PostGate::FrontDiscrete`
/// (`Front::AgentDisplayFocused`), a single discrete key may still post as long
/// as `reach.safe()` holds.
pub fn remote_stream_front_safe(
    gate: PostGate,
    host_windows: &[AppWindow],
    reach: KeyWindow,
) -> bool {
    if !reach.safe() {
        return false;
    }
    match gate {
        PostGate::FrontStream => {
            !host_windows.is_empty() && host_windows.iter().all(|w| w.on_agent_display)
        }
        PostGate::FrontDiscrete | PostGate::Background => true,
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
            KeyWindow::AgentDisplay(Some(id))
        }
        Some(id) => KeyWindow::Elsewhere(Some(id)),
        None if windows.iter().all(|w| w.on_agent_display) => KeyWindow::AgentDisplay(None),
        None => KeyWindow::Elsewhere(None),
    }
}

#[cfg(test)]
mod tests;
