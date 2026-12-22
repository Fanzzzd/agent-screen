use super::on_agent_display_at;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::key_window::{
    AppWindow, KeyWindow, RemoteWindow, key_window, remote_key_window,
};
use std::thread;
use std::time::Duration;

/// Result of a live frontmost reachability check before posting a key (#696).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiveReach {
    Safe,
    /// Focus moved to a disallowed window or unreadable focus (`self.refused`
    /// or `Busy::KeyWindow` populated).
    Refused,
    /// Focus stayed on the Agent Display, but a remote `FrontStream` now sees a
    /// host user window off-display and must re-gate through Accessibility.
    Regate,
}

/// Where keys posted to `target`'s app go, asked up to `tries` times 40 ms
/// apart until they stay on the Agent Displays, with the host app's windows as
/// last listed. Stops early if `stopped()` turns true (Takeover).
///
/// When `target.pid != host.pid` (an out-of-process hosted panel such as
/// `NSOpenPanel` or its Go-to-Folder sub-sheet, #696), checks BOTH the remote
/// view process's focused window and the host app's focused window against the
/// host app's on-screen windows and the remote process's panel bounds.
pub(super) fn key_window_now_checked(
    target: WindowTarget,
    host: WindowTarget,
    tries: usize,
    stopped: &dyn Fn() -> bool,
) -> (KeyWindow, Vec<crate::mac::windows::Window>) {
    let mut last = (KeyWindow::Elsewhere(None), Vec::new());
    for attempt in 0..tries {
        if stopped() {
            return (KeyWindow::Elsewhere(None), Vec::new());
        }
        if attempt > 0 {
            thread::sleep(Duration::from_millis(40));
            if stopped() {
                return (KeyWindow::Elsewhere(None), Vec::new());
            }
        }
        if target.pid == host.pid {
            let focused = crate::mac::ax::focused_window_id(target.pid);
            if stopped() {
                return (KeyWindow::Elsewhere(None), Vec::new());
            }
            if focused == Some(target.window_id) {
                return (KeyWindow::Target, Vec::new());
            }
            let windows: Vec<_> = crate::mac::windows::all()
                .into_iter()
                .filter(|w| w.target.pid == target.pid)
                .collect();
            let home = windows
                .iter()
                .find(|w| w.target.window_id == target.window_id)
                .and_then(|w| display_id_at(w.bounds));
            let listed: Vec<_> = windows
                .iter()
                .map(|w| {
                    let on_agent_display = on_agent_display_at(w.bounds);
                    AppWindow {
                        id: w.target.window_id,
                        on_agent_display,
                        on_other_display: on_agent_display
                            && home.is_some_and(|home| display_id_at(w.bounds) != Some(home)),
                    }
                })
                .collect();
            let reach = key_window(target.window_id, focused, &listed);
            if reach.safe() {
                return (reach, windows);
            }
            last = (reach, windows);
            continue;
        }

        // Out-of-process remote panel (`target.pid != host.pid`): check both
        // the remote XPC/appex process and the host app (#696).
        let remote_focused = crate::mac::ax::focused_window_id(target.pid);
        if stopped() {
            return (KeyWindow::Elsewhere(None), Vec::new());
        }
        let host_focused = crate::mac::ax::focused_window_id(host.pid);
        if stopped() {
            return (KeyWindow::Elsewhere(None), Vec::new());
        }
        let windows: Vec<_> = crate::mac::windows::all()
            .into_iter()
            .filter(|w| w.target.pid == host.pid)
            .collect();
        let remote_pairs =
            resolve_remote_views_with(target.window_id, remote_focused, attempt > 0, |fresh| {
                super::routing::remote_views_for(target.pid, fresh)
            });
        let home = windows
            .iter()
            .find(|w| w.target.window_id == host.window_id)
            .and_then(|w| display_id_at(w.bounds))
            .or_else(|| {
                remote_pairs
                    .iter()
                    .find(|&&(remote_id, _, _)| remote_id == target.window_id)
                    .and_then(|&(_, _, b)| display_id_at(b))
            });
        let host_listed: Vec<_> = windows
            .iter()
            .map(|w| {
                let on_agent_display = on_agent_display_at(w.bounds);
                AppWindow {
                    id: w.target.window_id,
                    on_agent_display,
                    on_other_display: on_agent_display
                        && home.is_some_and(|home| display_id_at(w.bounds) != Some(home)),
                }
            })
            .collect();
        let remote_listed: Vec<_> = remote_pairs
            .iter()
            .map(|&(remote_id, host_id, bounds)| {
                let on_agent_display = on_agent_display_at(bounds);
                RemoteWindow {
                    remote_id,
                    host_id,
                    on_agent_display,
                    on_other_display: on_agent_display
                        && home.is_some_and(|home| display_id_at(bounds) != Some(home)),
                }
            })
            .collect();
        let reach = remote_key_window(
            target.window_id,
            host.window_id,
            remote_focused,
            host_focused,
            &host_listed,
            &remote_listed,
        );
        if reach.safe() {
            return (reach, windows);
        }
        last = (reach, windows);
    }
    last
}

/// The display a window framed `bounds` is on.
fn display_id_at(bounds: Rect) -> Option<crate::model::DisplayId> {
    crate::mac::cg::active_displays()
        .into_iter()
        .find(|&d| crate::mac::cg::display_bounds(d).contains(bounds.mid()))
}

/// The display window `id` is on, checking on-screen windows first and
/// falling back to off-screen remote panel views (#696).
pub(super) fn display_id_of(id: u32) -> Option<crate::model::DisplayId> {
    crate::mac::windows::find(id)
        .map(|w| w.bounds)
        .or_else(|| super::routing::remote_view_bounds(id))
        .and_then(display_id_at)
}

/// The bounds of the display window `id` is on.
pub(super) fn display_of(id: u32) -> Option<Rect> {
    let window = crate::mac::windows::find(id)?;
    crate::mac::cg::active_displays()
        .into_iter()
        .map(crate::mac::cg::display_bounds)
        .find(|area| area.contains(window.bounds.mid()))
}

/// For a document window that draws its own title bar, a point 10 pt
/// outside its top-left corner. AppKit routes a click posted there to the
/// window by number and makes it key, but no view is there, and it is
/// beyond the 4 pt ring where a press resizes. Without it, AppKit drops the
/// next press as the window's first mouse, and every drag event after it
/// (custom-title-bar-first-press.md). Not for panels, lists and pop-ups:
/// they may close on a press outside them.
pub(super) fn beside(target: WindowTarget, bounds: Rect) -> Option<(f64, f64)> {
    let document = crate::mac::windows::find(target.window_id).is_some_and(|w| w.layer == 0);
    (document && crate::mac::ax::is_standard_window(target))
        .then_some((bounds.x - 10.0, bounds.y - 10.0))
}

/// A point on the strip along a window's top edge with nothing to press
/// there, as a tab in a full tab bar would be.
pub(super) fn title_bar_point(target: WindowTarget, bounds: Rect) -> Option<(f64, f64)> {
    [0.5, 0.6, 0.7, 0.8, 0.4, 0.3]
        .map(|f| (bounds.x + bounds.width * f, bounds.y + 6.0))
        .into_iter()
        .find(|&at| crate::mac::ax::on_title_bar(target, bounds, at))
}

/// Whether a cached remote-view snapshot must refresh live from
/// `cg::remote_panels()` before classifying focus (#696): true when
/// `remote_focused` is absent from `cached` (for example a newly opened
/// Go-to-Folder sheet whose host geometry stayed unchanged within
/// `PANEL_CACHE_TTL`), unknown (`None`), or `target_remote_id` is missing.
pub(super) fn needs_fresh_remote_views(
    target_remote_id: u32,
    remote_focused: Option<u32>,
    cached: &[(u32, u32, Rect)],
) -> bool {
    let has = |id: u32| cached.iter().any(|&(remote_id, _, _)| remote_id == id);
    !has(target_remote_id) || remote_focused.is_none_or(|id| !has(id))
}

fn resolve_remote_views_with(
    target_remote_id: u32,
    remote_focused: Option<u32>,
    force_fresh: bool,
    mut load: impl FnMut(bool) -> Vec<(u32, u32, Rect)>,
) -> Vec<(u32, u32, Rect)> {
    let pairs = load(force_fresh);
    if !force_fresh && needs_fresh_remote_views(target_remote_id, remote_focused, &pairs) {
        load(true)
    } else {
        pairs
    }
}

#[cfg(test)]
mod remote_cache_tests {
    use super::{needs_fresh_remote_views, resolve_remote_views_with};
    use crate::model::Rect;
    use agent_screen_model::key_window::{AppWindow, KeyWindow, RemoteWindow, remote_key_window};

    #[test]
    fn newly_opened_remote_sheet_missing_from_cache_refreshes_and_stays_safe() {
        let on_agent = Rect::new(2000.0, 100.0, 600.0, 400.0);
        let sheet_rect = Rect::new(2100.0, 180.0, 420.0, 120.0);
        let cached = vec![(8440, 49295, on_agent)];
        let fresh = vec![(8440, 49295, on_agent), (8441, 49301, sheet_rect)];

        assert!(needs_fresh_remote_views(8440, Some(8441), &cached));

        let mut fresh_calls = 0usize;
        let resolved = resolve_remote_views_with(8440, Some(8441), false, |want_fresh| {
            if want_fresh {
                fresh_calls += 1;
                fresh.clone()
            } else {
                cached.clone()
            }
        });
        assert_eq!(fresh_calls, 1);

        let host_listed = [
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
            AppWindow {
                id: 10,
                on_agent_display: false,
                on_other_display: false,
            },
        ];
        let remote_listed: Vec<_> = resolved
            .iter()
            .map(|&(remote_id, host_id, _)| RemoteWindow {
                remote_id,
                host_id,
                on_agent_display: true,
                on_other_display: false,
            })
            .collect();
        assert_eq!(
            remote_key_window(
                8440,
                49295,
                Some(8441),
                Some(49301),
                &host_listed,
                &remote_listed,
            ),
            KeyWindow::AgentDisplay
        );

        // Once the cache contains both target and focused sheet, no fresh scan runs.
        let mut cached_fresh_calls = 0usize;
        let hit = resolve_remote_views_with(8440, Some(8441), false, |want_fresh| {
            if want_fresh {
                cached_fresh_calls += 1;
            }
            fresh.clone()
        });
        assert_eq!(cached_fresh_calls, 0);
        assert_eq!(hit.len(), 2);

        // Unknown remote focus or missing target triggers a fresh scan.
        assert!(needs_fresh_remote_views(8440, None, &fresh));
        assert!(needs_fresh_remote_views(8440, Some(8440), &[]));
    }
}
