//! Claims and hiding for the first window of a cold launch.

use crate::control::off;
use crate::mac::catch::TabGuard;
use crate::mac::cg;
use crate::mac::claims::WindowOwnerClaims;
use crate::mac::{app, ax};
use crate::model::{DisplayId, WindowTarget};
use gpui::AsyncApp;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub(super) async fn reserve_launch_windows(
    pid: i32,
    windowless: bool,
    cx: &mut AsyncApp,
) -> Result<Option<WindowOwnerClaims>, String> {
    if windowless {
        return Ok(None);
    }
    match off(cx, move || crate::mac::claims::reserve_window_owner(pid)).await {
        Ok(claims) if !claims.is_empty() => {
            tracing::debug!("launch: window owner reservation for pid {pid} applied");
            Ok(Some(claims))
        }
        Ok(_) => {
            tracing::debug!("launch: window owner reservations unsupported");
            Ok(None)
        }
        Err(error) => {
            tracing::warn!("launch: window owner reservation for pid {pid} failed: {error}");
            Err(error)
        }
    }
}

pub(super) struct HideGuard {
    stopped: Arc<AtomicBool>,
    task: Option<gpui::Task<()>>,
}

impl HideGuard {
    /// Stop the last poll before the caller exposes the app. Dropping the task
    /// alone can cancel it between its hide call and the next poll.
    pub(super) async fn stop(mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(task) = self.task.take() {
            task.await;
        }
    }
}

impl Drop for HideGuard {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

pub(super) fn hide_while_starting(pid: i32, cx: &AsyncApp) -> HideGuard {
    app::hide(pid);
    let stopped = Arc::new(AtomicBool::new(false));
    let watch = Arc::clone(&stopped);
    let executor = cx.background_executor().clone();
    let task = cx.background_executor().spawn(async move {
        while !watch.load(Ordering::Acquire) {
            if !app::is_hidden(pid) {
                app::hide(pid);
            }
            executor.timer(Duration::from_millis(5)).await;
        }
    });
    HideGuard {
        stopped,
        task: Some(task),
    }
}

pub(super) fn launch_recovery(name: &str, detail: &str, hidden: bool) -> String {
    if hidden {
        format!(
            "{name} started, but {detail}. {name} remains hidden. Call place_window with app \"{name}\" to recover it."
        )
    } else {
        format!("{name} did not start, because {detail}.")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Placement {
    Complete,
    Incomplete,
}

pub(super) const PLACEMENT_ATTEMPTS: u32 = 150;
pub(super) const RECOVERY_PLACEMENT_ATTEMPTS: u32 = 5;

#[expect(
    clippy::too_many_arguments,
    reason = "placement threads the target, display, launch state, and its wait"
)]
pub(super) async fn show_on_display(
    pid: i32,
    bounds: crate::model::Rect,
    display: DisplayId,
    before: HashSet<u32>,
    tabs: TabGuard,
    hide_guard: Option<HideGuard>,
    cx: &mut AsyncApp,
    attempts: u32,
) -> Placement {
    let mut placed = false;
    for _ in 0..attempts {
        // Browsers show themselves as they start, which draws their
        // first window on the user's screen: hide them again until it
        // sits on the display.
        let before = before.clone();
        let tabs = tabs.clone();
        let did_move = off(cx, move || {
            if !app::is_hidden(pid) {
                app::hide(pid);
            }
            // The AX element can lag the WindowServer entry. Claim from the
            // WindowServer inventory first so OmniWM withholds the window
            // before its first admission.
            for window_id in cg::on_screen_ids_where(|p, layer, bounds| {
                p == pid && layer == 0 && bounds.width > 40.0 && bounds.height > 40.0
            }) {
                if !before.contains(&window_id) && !tabs.blocks(WindowTarget { pid, window_id }) {
                    crate::mac::claims::claim(window_id, display);
                }
            }
            let moved = ax::move_all_into(pid, bounds);
            // AX reports its write before WindowServer lists the new frame.
            // Keep the app hidden until every window it can move is on the display.
            !moved.is_empty() && cg::ax_windows_in(pid, bounds, &moved)
        })
        .await;
        if did_move {
            placed = true;
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
    if let Some(guard) = hide_guard {
        guard.stop().await;
    }
    if !placed {
        return Placement::Incomplete;
    }
    off(cx, move || app::unhide(pid)).await;
    Placement::Complete
}
