//! Claims and hiding for the first window of a cold launch.

use super::Launched;
use super::coordinator::{classify_cancellation, note_user_intervened_on_core};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::catch::TabGuard;
use crate::mac::cg;
use crate::mac::claims::{OwnerReservationError, WindowOwnerClaims};
use crate::mac::{app, ax};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::launch::LaunchId;
use gpui::{AsyncApp, Entity};
use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Thread-safe validity predicate checked immediately before hiding, moving, or
/// unhiding a window so an ended display, Takeover, or user action in the app
/// never lets launch placement mutate state.
pub(super) type ValidityCheck = Arc<dyn Fn() -> bool + Send + Sync>;

#[cfg(test)]
pub(super) fn build_validity_guard(
    live_flag: Arc<AtomicBool>,
    stopped: impl Fn() -> bool + Send + Sync + 'static,
    user_acted: impl Fn() -> bool + Send + Sync + 'static,
) -> ValidityCheck {
    Arc::new(move || live_flag.load(Ordering::Acquire) && !stopped() && !user_acted())
}

pub(super) enum LaunchReservation {
    /// Active claim provider(s) accepted the window-owner reservation.
    Reserved(WindowOwnerClaims),
    /// No active provider needed or advertised window-owner reservations.
    NotNeeded,
    /// An active provider explicitly refused the reservation in an applied ack.
    Refused(String),
    /// Transient failure: provider stopped, capability vanished, I/O error, or timeout.
    Unavailable(String),
}

pub(super) async fn reserve_launch_windows(
    pid: i32,
    windowless: bool,
    cx: &mut AsyncApp,
) -> LaunchReservation {
    if windowless {
        return LaunchReservation::NotNeeded;
    }
    match off(cx, move || crate::mac::claims::reserve_window_owner(pid)).await {
        Ok(claims) if !claims.is_empty() => {
            tracing::debug!("launch: window owner reservation for pid {pid} applied");
            LaunchReservation::Reserved(claims)
        }
        Ok(_) => {
            tracing::debug!("launch: window owner reservations unsupported");
            LaunchReservation::NotNeeded
        }
        Err(OwnerReservationError::Refused(error)) => {
            tracing::warn!("launch: window owner reservation for pid {pid} refused: {error}");
            LaunchReservation::Refused(error)
        }
        Err(OwnerReservationError::Unavailable(error)) => {
            tracing::warn!("launch: window owner reservation for pid {pid} unavailable: {error}");
            LaunchReservation::Unavailable(error)
        }
    }
}

pub(super) enum ReservationOutcome {
    /// Proceed with the launch, holding any active reservation guard.
    Continue(Option<WindowOwnerClaims>),
    /// Abort the launch immediately: `OmniWM` explicitly refused the reservation.
    Fail(String),
}

/// Decide how a launch proceeds after [`reserve_launch_windows`]. Only an
/// explicit `OmniWM` refusal aborts the launch; transient unavailability
/// (disappearing provider, I/O failure, or timeout) logs and continues so a
/// transient provider issue does not break app launches.
pub(super) fn reservation_decision(
    reservation: LaunchReservation,
    name: &str,
    hide: bool,
) -> ReservationOutcome {
    match reservation {
        LaunchReservation::Reserved(claims) => ReservationOutcome::Continue(Some(claims)),
        LaunchReservation::NotNeeded => ReservationOutcome::Continue(None),
        LaunchReservation::Unavailable(error) => {
            tracing::warn!(
                "launch: continuing {name} without OmniWM window owner reservation: {error}"
            );
            ReservationOutcome::Continue(None)
        }
        LaunchReservation::Refused(error) => {
            let detail = format!("Agent Screen could not reserve its windows with OmniWM: {error}");
            ReservationOutcome::Fail(launch_recovery(name, &detail, hide))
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Placement {
    Complete(Vec<u32>),
    Incomplete { saw_window: bool },
    Cancelled,
}

/// Whether `launch_now` should unhide the app after `show_on_display` finishes
/// without a confirmed placement. `AppKit` makes a deferred window only once
/// its app shows. Keeps the app hidden whenever a confirmation provider may
/// take its new windows (`unreserved`), any attempt observed a window (moved,
/// failed, or undescribed), or the app doesn't answer that it has none
/// (`windows`).
pub(super) fn should_unhide_after_incomplete(
    placement: &Placement,
    unreserved: bool,
    windows: Option<&ax::QuickWindows>,
) -> bool {
    matches!(placement, Placement::Incomplete { saw_window: false })
        && !unreserved
        && windows.is_some_and(|w| !w.incomplete && w.windows.is_empty())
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
    /// When set (e.g. hidden recovery), restrict both pre-claims and AX moves
    /// strictly to these verified window IDs so newly appearing windows cannot
    /// bypass coordinator approval.
    pub(super) only_windows: Option<HashSet<u32>>,
    /// Whether the launch holds the app's new windows with the confirmation
    /// provider. A deferred window has no ID to claim before its app shows.
    pub(super) reserved: bool,
    pub(super) tabs: TabGuard,
    pub(super) attempts: u32,
    pub(super) budget: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AttemptOutcome {
    Placed(Vec<u32>),
    Retry { saw_window: bool },
    Cancelled,
}

fn evaluate_move_outcome(
    outcome: &ax::MoveAllOutcome,
    may_make: bool,
    bounds: Rect,
    only_windows: Option<&HashSet<u32>>,
    frames: impl FnOnce() -> Vec<(u32, i64, Rect)>,
    ax_status: impl FnOnce() -> Option<ax::QuickWindows>,
) -> AttemptOutcome {
    if outcome.cancelled {
        return AttemptOutcome::Cancelled;
    }
    let made = ax::MoveAllOutcome {
        unmade: 0,
        ..outcome.clone()
    };
    let only_unmade = made == ax::MoveAllOutcome::default() && outcome.unmade > 0;
    if !(only_unmade || made.is_complete()) || (outcome.unmade > 0 && !may_make) {
        return AttemptOutcome::Retry {
            saw_window: outcome.saw_window(),
        };
    }
    let covered = if let Some(allowed) = only_windows {
        // Query AX first, then refresh WindowServer frames immediately after.
        let status = ax_status();
        super::hidden_recovery::recovery_unhide_allowed(
            outcome,
            allowed,
            &frames(),
            bounds,
            status.as_ref(),
        )
    } else {
        let (moved, others): (Vec<_>, Vec<_>) = frames()
            .into_iter()
            .partition(|(id, ..)| outcome.moved.contains(id));
        (outcome.unmade == 0 || !cg::any_normal_window(&others))
            && (only_unmade || cg::all_windows_in_frames(&outcome.moved, &moved, bounds))
    };
    if covered {
        AttemptOutcome::Placed(outcome.moved.clone())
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
    FUnhide: FnOnce(Vec<u32>) -> FutUnhide,
    FutUnhide: Future<Output = bool>,
    FNow: FnMut() -> Instant,
    FSleep: FnMut(Duration) -> FutSleep,
    FutSleep: Future<Output = ()>,
{
    let mut placed: Option<Vec<u32>> = None;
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
            AttemptOutcome::Placed(moved) => {
                placed = Some(moved);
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
    let Some(moved) = placed else {
        return Placement::Incomplete { saw_window };
    };
    if (run.unhide)(moved.clone()).await {
        Placement::Complete(moved)
    } else if !(run.still_valid)() {
        Placement::Cancelled
    } else {
        Placement::Incomplete { saw_window: true }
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
        only_windows,
        reserved,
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
    let unhide_allowed = only_windows.clone();

    run_show_on_display(PlacementRun {
        attempts,
        deadline,
        still_valid: &*still_valid,
        attempt_place: move |overall_deadline| {
            let before = before.clone();
            let only_windows = only_windows.clone();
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
                        if only_windows
                            .as_ref()
                            .is_none_or(|allowed| allowed.contains(&window_id))
                            && !before.contains(&window_id)
                            && !tabs.blocks(WindowTarget { pid, window_id })
                        {
                            crate::mac::claims::claim_confirmed(window_id, display);
                        }
                    }
                    if !check() {
                        return AttemptOutcome::Cancelled;
                    }
                    let outcome = match only_windows.as_ref() {
                        Some(allowed) => ax::move_selected_into_if(pid, bounds, allowed, &*check),
                        None => ax::move_all_into_if(pid, bounds, &*check),
                    };
                    if !check() {
                        return AttemptOutcome::Cancelled;
                    }
                    // AX reports its write before WindowServer lists the new frame.
                    // Keep the app hidden until every eligible window is on the display.
                    evaluate_move_outcome(
                        &outcome,
                        reserved || !crate::mac::claims::requires_confirmation(),
                        bounds,
                        only_windows.as_ref(),
                        || cg::frames_of(pid),
                        || ax::windows_quick_status(pid),
                    )
                })
                .await
            }
        },
        stop_hide: move || async move {
            if let Some(guard) = hide_guard {
                guard.stop().await;
            }
        },
        unhide: move |moved: Vec<u32>| async move {
            off(&unhide_cx, move || {
                if !check_unhide() {
                    return false;
                }
                if let Some(allowed) = unhide_allowed.as_ref()
                    && !super::hidden_recovery::verify_recovery_unhide(pid, bounds, allowed, &moved)
                {
                    return false;
                }
                // The provider may have started since the last attempt.
                if !reserved
                    && crate::mac::claims::requires_confirmation()
                    && ax::windows_quick_status(pid).is_none_or(|w| w.incomplete)
                {
                    return false;
                }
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

pub(super) struct HiddenColdStart<'a> {
    pub(super) core: &'a Entity<Core>,
    pub(super) launch_id: LaunchId,
    pub(super) display_lifetime: u64,
    pub(super) id: DisplayId,
    pub(super) name: &'a str,
    pub(super) show: ShowOnDisplay,
    pub(super) hide_guard: Option<HideGuard>,
    pub(super) still_valid: ValidityCheck,
}

pub(super) async fn place_hidden_cold_start(
    h: HiddenColdStart<'_>,
    cx: &mut AsyncApp,
) -> Result<Option<Launched>, ControlError> {
    let pid = h.show.pid;
    let reserved = h.show.reserved;
    let placement = show_on_display(h.show, h.hide_guard, Arc::clone(&h.still_valid), cx).await;
    if placement == Placement::Cancelled {
        // Nobody intervened when the app quit, as a second instance does.
        if off(cx, move || app::process_identity(pid)).await.is_none() {
            return Ok(None);
        }
        let intervention =
            classify_cancellation(h.core, h.launch_id, h.id, h.display_lifetime, cx)?;
        note_user_intervened_on_core(h.core, h.launch_id, intervention, cx);
        return Ok(Some(Launched::user_intervened(false, intervention)));
    }
    if matches!(placement, Placement::Incomplete { .. }) {
        let check = h.still_valid;
        off(cx, move || {
            let windows = ax::windows_quick_status(pid)
                .filter(|_| !cg::any_normal_window(&cg::frames_of(pid)));
            let unreserved = !reserved && crate::mac::claims::requires_confirmation();
            if should_unhide_after_incomplete(&placement, unreserved, windows.as_ref()) && check() {
                app::unhide(pid);
            }
        })
        .await;
        tracing::debug!(
            "launch: {} (pid {pid}) had no confirmed window after initial placement; continuing to open_window",
            h.name
        );
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
