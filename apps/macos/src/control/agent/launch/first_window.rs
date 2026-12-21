//! Claims and hiding for the first window of a cold launch.

use crate::control::off;
use crate::mac::catch::TabGuard;
use crate::mac::cg;
use crate::mac::claims::WindowOwnerClaims;
use crate::mac::{app, ax};
use crate::model::{DisplayId, Rect, WindowTarget};
use gpui::AsyncApp;
use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Thread-safe validity predicate checked immediately before moving or unhiding
/// a window so an ended display or Takeover never lets placement mutate state.
pub(super) type ValidityCheck = Arc<dyn Fn() -> bool + Send + Sync>;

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

pub(super) fn hide_while_starting(
    pid: i32,
    still_valid: ValidityCheck,
    cx: &AsyncApp,
) -> HideGuard {
    if still_valid() {
        app::hide(pid);
    }
    let stopped = Arc::new(AtomicBool::new(false));
    let watch = Arc::clone(&stopped);
    let executor = cx.background_executor().clone();
    let task = cx.background_executor().spawn(async move {
        while !watch.load(Ordering::Acquire) && still_valid() {
            if !app::is_hidden(pid) && still_valid() {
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
    Incomplete { saw_window: bool },
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ColdLaunchAction {
    /// Keep going into `open_window` / `settle_window` / `watch_cold_start`.
    Continue { unhide: bool },
    /// Hard error: `OmniWM` explicitly refused the launch reservation.
    FailRefusal,
}

/// Decide how a cold launch continues after `reserve_launch_windows` and
/// `show_on_display`. Only an explicit `OmniWM` reservation refusal aborts the
/// launch; `Placement::Incomplete` always falls through to `open_window` and
/// `watch_cold_start`, keeping the app hidden whenever a confirmation-requiring
/// provider is active or an unplaced window already exists.
pub(super) fn cold_launch_action(
    reservation_refused: bool,
    placement: Placement,
    provider_confirmation: bool,
    has_unplaced_window: bool,
) -> ColdLaunchAction {
    if reservation_refused {
        return ColdLaunchAction::FailRefusal;
    }
    match placement {
        Placement::Complete | Placement::Cancelled => ColdLaunchAction::Continue { unhide: false },
        Placement::Incomplete { saw_window } => ColdLaunchAction::Continue {
            unhide: !provider_confirmation && !saw_window && !has_unplaced_window,
        },
    }
}

pub(super) const PLACEMENT_ATTEMPTS: u32 = 150;
pub(super) const RECOVERY_PLACEMENT_ATTEMPTS: u32 = 5;
pub(super) const PLACEMENT_BUDGET: Duration = Duration::from_secs(5);
pub(super) const RECOVERY_PLACEMENT_BUDGET: Duration = Duration::from_secs(5);

pub(super) struct ShowOnDisplay {
    pub(super) pid: i32,
    pub(super) bounds: Rect,
    pub(super) display: DisplayId,
    pub(super) before: HashSet<u32>,
    pub(super) tabs: TabGuard,
    pub(super) attempts: u32,
    pub(super) budget: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttemptOutcome {
    Placed,
    Retry { saw_window: bool },
    Cancelled,
}

fn evaluate_move_outcome(
    outcome: &ax::MoveAllOutcome,
    frames: &[(u32, i64, Rect)],
    bounds: Rect,
) -> AttemptOutcome {
    if outcome.cancelled {
        return AttemptOutcome::Cancelled;
    }
    let saw_window = outcome.failed > 0 || !outcome.moved.is_empty();
    if outcome.failed > 0 || outcome.moved.is_empty() {
        return AttemptOutcome::Retry { saw_window };
    }
    if cg::all_windows_in_frames(&outcome.moved, frames, bounds) {
        AttemptOutcome::Placed
    } else {
        AttemptOutcome::Retry { saw_window: true }
    }
}

struct PlacementRun<'a, FAttempt, FStop, FUnhide, FNow, FSleep> {
    attempts: u32,
    deadline: Instant,
    still_valid: &'a dyn Fn() -> bool,
    attempt_place: FAttempt,
    stop_hide: FStop,
    unhide: FUnhide,
    now: FNow,
    sleep: FSleep,
}

async fn run_show_on_display<
    FAttempt,
    FutAttempt,
    FStop,
    FutStop,
    FUnhide,
    FutUnhide,
    FNow,
    FSleep,
    FutSleep,
>(
    mut run: PlacementRun<'_, FAttempt, FStop, FUnhide, FNow, FSleep>,
) -> Placement
where
    FAttempt: FnMut(Instant) -> FutAttempt,
    FutAttempt: Future<Output = AttemptOutcome>,
    FStop: FnOnce() -> FutStop,
    FutStop: Future<Output = ()>,
    FUnhide: FnOnce() -> FutUnhide,
    FutUnhide: Future<Output = bool>,
    FNow: FnMut() -> Instant,
    FSleep: FnMut(Duration) -> FutSleep,
    FutSleep: Future<Output = ()>,
{
    let mut placed = false;
    let mut cancelled = false;
    let mut saw_window = false;
    for attempt in 0..run.attempts {
        if !(run.still_valid)() {
            cancelled = true;
            break;
        }
        if attempt > 0 && (run.now)() >= run.deadline {
            break;
        }
        match (run.attempt_place)(run.deadline).await {
            AttemptOutcome::Placed => {
                placed = true;
                break;
            }
            AttemptOutcome::Cancelled => {
                cancelled = true;
                break;
            }
            AttemptOutcome::Retry {
                saw_window: attempt_saw,
            } => {
                saw_window |= attempt_saw;
            }
        }
        let after = (run.now)();
        if after >= run.deadline {
            break;
        }
        let wait = Duration::from_millis(20).min(run.deadline.saturating_duration_since(after));
        if !wait.is_zero() {
            (run.sleep)(wait).await;
        }
    }
    (run.stop_hide)().await;
    if cancelled || !(run.still_valid)() {
        return Placement::Cancelled;
    }
    if !placed {
        return Placement::Incomplete { saw_window };
    }
    if (run.unhide)().await {
        Placement::Complete
    } else {
        Placement::Cancelled
    }
}

pub(super) async fn show_on_display(
    config: ShowOnDisplay,
    hide_guard: Option<HideGuard>,
    still_valid: ValidityCheck,
    cx: &mut AsyncApp,
) -> Placement {
    let ShowOnDisplay {
        pid,
        bounds,
        display,
        before,
        tabs,
        attempts,
        budget,
    } = config;
    let deadline = Instant::now() + budget;
    let attempt_cx = cx.clone();
    let unhide_cx = cx.clone();
    let sleep_executor = cx.background_executor().clone();
    let check_attempt = Arc::clone(&still_valid);
    let check_unhide = Arc::clone(&still_valid);

    run_show_on_display(PlacementRun {
        attempts,
        deadline,
        still_valid: &*still_valid,
        attempt_place: move |overall_deadline| {
            let before = before.clone();
            let tabs = tabs.clone();
            let check = Arc::clone(&check_attempt);
            let cx = attempt_cx.clone();
            async move {
                off(&cx, move || {
                    let _budget = crate::mac::claims::confirm_before(overall_deadline);
                    if !check() {
                        return AttemptOutcome::Cancelled;
                    }
                    // Browsers show themselves as they start, which draws their
                    // first window on the user's screen: hide them again until it
                    // sits on the display.
                    if !app::is_hidden(pid) {
                        app::hide(pid);
                    }
                    // The AX element can lag the WindowServer entry. Claim from the
                    // WindowServer inventory first so OmniWM withholds the window
                    // before its first admission.
                    for window_id in cg::on_screen_ids_where(|p, layer, frame| {
                        p == pid && layer == 0 && frame.width > 40.0 && frame.height > 40.0
                    }) {
                        if !check() {
                            return AttemptOutcome::Cancelled;
                        }
                        if Instant::now() >= overall_deadline {
                            break;
                        }
                        if !before.contains(&window_id)
                            && !tabs.blocks(WindowTarget { pid, window_id })
                        {
                            crate::mac::claims::claim(window_id, display);
                        }
                    }
                    if !check() {
                        return AttemptOutcome::Cancelled;
                    }
                    let outcome = ax::move_all_into_if(pid, bounds, &*check);
                    if outcome.cancelled || !check() {
                        return AttemptOutcome::Cancelled;
                    }
                    if outcome.failed > 0 || outcome.moved.is_empty() {
                        return AttemptOutcome::Retry {
                            saw_window: outcome.failed > 0 || !outcome.moved.is_empty(),
                        };
                    }
                    // AX reports its write before WindowServer lists the new frame.
                    // Keep the app hidden until every eligible window is on the display.
                    let frames: Vec<(u32, i64, Rect)> = cg::windows_of(pid)
                        .into_iter()
                        .map(|w| (w.target.window_id, w.layer, w.bounds))
                        .collect();
                    evaluate_move_outcome(&outcome, &frames, bounds)
                })
                .await
            }
        },
        stop_hide: move || async move {
            if let Some(guard) = hide_guard {
                guard.stop().await;
            }
        },
        unhide: move || async move {
            off(&unhide_cx, move || {
                if !check_unhide() {
                    return false;
                }
                app::unhide(pid);
                true
            })
            .await
        },
        now: Instant::now,
        sleep: move |duration| {
            let executor = sleep_executor.clone();
            async move { executor.timer(duration).await }
        },
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn display_bounds() -> Rect {
        Rect::new(1728.0, 0.0, 1280.0, 800.0)
    }

    fn on_display() -> Rect {
        Rect::new(1900.0, 100.0, 800.0, 600.0)
    }

    fn on_user_screen() -> Rect {
        Rect::new(100.0, 100.0, 800.0, 600.0)
    }

    #[test]
    fn cold_launch_fails_only_on_explicit_omniwm_refusal_not_incomplete_placement() {
        assert_eq!(
            cold_launch_action(
                true,
                Placement::Incomplete { saw_window: false },
                true,
                false
            ),
            ColdLaunchAction::FailRefusal
        );
        // Without OmniWM and with no unplaced windows (slow >3s or window-less app),
        // continue into open_window and restore main's non-OmniWM unhide behavior.
        assert_eq!(
            cold_launch_action(
                false,
                Placement::Incomplete { saw_window: false },
                false,
                false
            ),
            ColdLaunchAction::Continue { unhide: true }
        );
        // With OmniWM active, Incomplete keeps the app hidden and still continues
        // into open_window / watch_cold_start so Step::Recover catches late windows.
        assert_eq!(
            cold_launch_action(
                false,
                Placement::Incomplete { saw_window: false },
                true,
                false
            ),
            ColdLaunchAction::Continue { unhide: false }
        );
        // If any attempt saw a window or an unplaced window exists, never unhide.
        assert_eq!(
            cold_launch_action(
                false,
                Placement::Incomplete { saw_window: true },
                false,
                false
            ),
            ColdLaunchAction::Continue { unhide: false }
        );
        assert_eq!(
            cold_launch_action(
                false,
                Placement::Incomplete { saw_window: false },
                false,
                true
            ),
            ColdLaunchAction::Continue { unhide: false }
        );
        assert_eq!(
            cold_launch_action(false, Placement::Cancelled, false, false),
            ColdLaunchAction::Continue { unhide: false }
        );
    }

    #[test]
    fn mixed_success_multi_window_placement_never_unhides_failed_window() {
        let bounds = display_bounds();
        // Window 1 moved onto the display, window 2 failed to move.
        let mixed = ax::MoveAllOutcome {
            moved: vec![1],
            failed: 1,
            cancelled: false,
        };
        let frames = vec![(1, 0, on_display()), (2, 0, on_user_screen())];
        assert_eq!(
            evaluate_move_outcome(&mixed, &frames, bounds),
            AttemptOutcome::Retry { saw_window: true }
        );

        // Both reported moved, but window 2 has not landed inside display bounds yet.
        let unconfirmed = ax::MoveAllOutcome {
            moved: vec![1, 2],
            failed: 0,
            cancelled: false,
        };
        assert_eq!(
            evaluate_move_outcome(&unconfirmed, &frames, bounds),
            AttemptOutcome::Retry { saw_window: true }
        );

        // Window 2 missing from WindowServer frames also stays unconfirmed.
        let missing_second = vec![(1, 0, on_display())];
        assert_eq!(
            evaluate_move_outcome(&unconfirmed, &missing_second, bounds),
            AttemptOutcome::Retry { saw_window: true }
        );

        // Only once every eligible window moved AND landed inside bounds is it placed.
        let both_on = vec![(1, 0, on_display()), (2, 0, on_display())];
        assert_eq!(
            evaluate_move_outcome(&unconfirmed, &both_on, bounds),
            AttemptOutcome::Placed
        );

        let unhid = Cell::new(false);
        let start = Instant::now();
        let placement = futures::executor::block_on(run_show_on_display(PlacementRun {
            attempts: 3,
            deadline: start + Duration::from_secs(5),
            still_valid: &|| true,
            attempt_place: |_| {
                let outcome = evaluate_move_outcome(&mixed, &frames, bounds);
                async move { outcome }
            },
            stop_hide: || async {},
            unhide: || {
                unhid.set(true);
                async { true }
            },
            now: || start,
            sleep: |_| async {},
        }));
        assert_eq!(placement, Placement::Incomplete { saw_window: true });
        assert!(
            !unhid.get(),
            "mixed-success placement must never unhide a failed window onto the user's screen"
        );
    }

    #[test]
    fn overall_deadline_bounds_retries_across_attempts() {
        let start = Instant::now();
        let clock = Cell::new(start);
        let attempts_run = Cell::new(0u32);
        let unhid = Cell::new(false);
        let placement = futures::executor::block_on(run_show_on_display(PlacementRun {
            attempts: PLACEMENT_ATTEMPTS,
            deadline: start + Duration::from_secs(5),
            still_valid: &|| true,
            attempt_place: |_| {
                attempts_run.set(attempts_run.get() + 1);
                // Simulate each attempt burning 2 s waiting on OmniWM acknowledgements.
                clock.set(clock.get() + Duration::from_secs(2));
                async { AttemptOutcome::Retry { saw_window: false } }
            },
            stop_hide: || async {},
            unhide: || {
                unhid.set(true);
                async { true }
            },
            now: || clock.get(),
            sleep: |d| {
                clock.set(clock.get() + d);
                async {}
            },
        }));
        assert_eq!(placement, Placement::Incomplete { saw_window: false });
        assert_eq!(attempts_run.get(), 3);
        assert!(!unhid.get());
    }

    #[test]
    fn takeover_or_display_end_cancels_before_move_and_before_unhide() {
        let start = Instant::now();

        // Invalid before first move: neither attempt_place nor unhide runs.
        let moved = Cell::new(false);
        let unhid = Cell::new(false);
        let placement = futures::executor::block_on(run_show_on_display(PlacementRun {
            attempts: 5,
            deadline: start + Duration::from_secs(5),
            still_valid: &|| false,
            attempt_place: |_| {
                moved.set(true);
                async { AttemptOutcome::Placed }
            },
            stop_hide: || async {},
            unhide: || {
                unhid.set(true);
                async { true }
            },
            now: || start,
            sleep: |_| async {},
        }));
        assert_eq!(placement, Placement::Cancelled);
        assert!(!moved.get());
        assert!(!unhid.get());

        // Valid during move, then invalidated before unhide (Takeover/display end TOCTOU).
        let valid = Cell::new(true);
        let unhid = Cell::new(false);
        let placement = futures::executor::block_on(run_show_on_display(PlacementRun {
            attempts: 5,
            deadline: start + Duration::from_secs(5),
            still_valid: &|| valid.get(),
            attempt_place: |_| async { AttemptOutcome::Placed },
            stop_hide: || {
                // Takeover starts while stop_hide awaits.
                valid.set(false);
                async {}
            },
            unhide: || {
                unhid.set(true);
                async { true }
            },
            now: || start,
            sleep: |_| async {},
        }));
        assert_eq!(placement, Placement::Cancelled);
        assert!(
            !unhid.get(),
            "Takeover or display end before unhide must suppress unhide"
        );
    }
}
