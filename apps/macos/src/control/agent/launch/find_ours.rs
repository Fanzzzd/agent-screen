//! Finds the window that answers a launch.

use super::super::windows::reopen::reopen_watch_user_took;
use super::plan::PageWindow;
use super::running::shows_document;
use super::{LaunchAttempt, PendingWindow};
use crate::mac::{ax, devtools, windows};
use std::time::Duration;

/// Finds the window that answers a launch.
///
/// A running app may be the user's: its new window is the one the catch
/// took, never one the user opens meanwhile. A starting app's windows are
/// all Agent Screen's. Off the main thread: reading a window's document
/// asks the app, which may be busy.
#[derive(Clone)]
pub(super) struct FindOurs {
    before: std::collections::HashSet<u32>,
    all_before: std::collections::HashSet<u32>,
    closed_reopenable: std::collections::HashSet<u32>,
    stale_wids: std::collections::HashSet<u32>,
    document: Option<std::path::PathBuf>,
    page: Option<(String, PageWindow)>,
    url: Option<String>,
    reopen_only: Option<u32>,
    pid: i32,
    bounds: crate::model::Rect,
    was_running: bool,
}

impl FindOurs {
    pub(super) fn new(a: &LaunchAttempt<'_>, pending: &PendingWindow) -> Self {
        Self {
            before: a.before.clone(),
            all_before: a.all_before.clone(),
            closed_reopenable: pending.closed_reopenable.clone(),
            stale_wids: pending.stale_reopen.iter().map(|&(_, w)| w).collect(),
            document: a.document.clone(),
            page: pending.pipe_page.clone(),
            url: a.target.filter(|_| a.is_url).map(String::from),
            reopen_only: a.start.reopen_only,
            pid: a.pid,
            bounds: a.bounds,
            was_running: a.was_running,
        }
    }

    pub(super) fn find(
        self,
        taken: Option<u32>,
        reopen_watch_id: Option<u64>,
    ) -> Option<windows::Window> {
        let Self {
            before,
            all_before,
            closed_reopenable,
            stale_wids,
            document,
            page,
            url,
            reopen_only,
            pid,
            bounds,
            was_running,
        } = self;
        // The frame of the window that shows the pipe's page now, read
        // beside the system's list so a window being moved still matches.
        let page_frame = page.as_ref().and_then(|(target, _)| {
            devtools::channel(pid, Duration::from_secs(1))?
                .window_of(target)
                .map(|(_, frame)| frame)
        });
        let kind = page.as_ref().map(|(_, kind)| *kind);
        // Whether `w` is the window that shows the pipe's page.
        let page_window = |w: &windows::Window| match kind? {
            PageWindow::New | PageWindow::Open => Some(
                page_frame
                    .is_some_and(|f| agent_screen_model::agent_browser::same_frame(f, w.bounds)),
            ),
            // Found by the page it shows, on this display.
            PageWindow::Frameless => Some(
                bounds.contains(w.bounds.mid())
                    && url.as_deref().is_none_or(|url| {
                        ax::web_url(w.target)
                            .is_some_and(|shown| agent_screen_model::launch::same_page(url, &shown))
                    }),
            ),
        };
        let in_open_window = matches!(kind, Some(PageWindow::Open | PageWindow::Frameless));
        let all = windows::all();
        if let Some(found) = all.iter().find(|w| {
            w.target.pid == pid
                && w.layer == 0
                && reopen_only.is_none_or(|only| only == w.target.window_id)
                && (in_open_window || !before.contains(&w.target.window_id))
                && agent_screen_model::launch::answers_launch(
                    was_running,
                    page_window(w),
                    taken == Some(w.target.window_id),
                    // Asked only when nothing else decides: it asks the app.
                    || {
                        document
                            .as_deref()
                            .is_some_and(|d| shows_document(w.target, d))
                    },
                )
        }) {
            return Some(found.clone());
        }
        // Background reopen fallback (#413): if the app had no open windows
        // and created or ordered front a single main AXWindow without
        // firing `AXWindowCreated`, claim it ONLY when no display owns it,
        // its AXRole is `AXWindow`, the user did not act in the app since
        // the reopen began, and exactly one new or previously off-screen
        // layer-0 window appeared. A window that existed off screen, as
        // WeChat's closed main window, counts once it comes on screen;
        // one a display recorded only as closed (stale) counts too.
        // place_window's reopen of one window takes only that window.
        if let Some(watch_id) = reopen_watch_id
            && taken.is_none()
        {
            let mut candidates = all.into_iter().filter(|w| {
                w.target.pid == pid
                    && w.layer == 0
                    && reopen_only.is_none_or(|only| only == w.target.window_id)
                    && !before.contains(&w.target.window_id)
                    && (!all_before.contains(&w.target.window_id)
                        || closed_reopenable.contains(&w.target.window_id))
            });
            if let (Some(only), None) = (candidates.next(), candidates.next())
                && (windows::recorded_owner(only.target.window_id).is_none()
                    || stale_wids.contains(&only.target.window_id))
                && ax::window_element(only.target).is_some_and(|el| {
                    ax::string_attribute(&el, "AXRole").as_deref() == Some("AXWindow")
                })
                && !reopen_watch_user_took(watch_id)
            {
                return Some(only);
            }
        }
        None
    }
}
