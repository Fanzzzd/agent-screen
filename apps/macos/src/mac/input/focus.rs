use super::on_agent_display_at;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::key_window::{
    AppWindow, KeyWindow, RemoteWindow, key_window, remote_key_window,
};
use std::thread;
use std::time::Duration;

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
        let remote_pairs = super::routing::remote_views_for(target.pid, attempt > 0);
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
