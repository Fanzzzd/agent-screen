//! Hidden-app recovery during cold-start late-window watching.

use super::super::windows::strays::still_agents;
use super::coordinator::{
    LateWindowActivity, LateWindowCheck, classify_cancellation, confirm_late_window_on_core,
    deadline_from_now, evaluate_late_window_on_core, note_user_intervened_on_core,
};
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::launch::{LateWindowVerdict, LaunchId};
use gpui::{AsyncApp, Entity};
use std::time::Instant;

/// Result of attempting deadline-time recovery of a hidden cold-started app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HiddenRecoveryOutcome {
    /// At least one window was confirmed placed on the display and confirmed
    /// in `LaunchCoordinator`.
    Placed(Vec<u32>),
    /// Placement could not be confirmed yet; windows remain marked pending.
    Pending,
    /// Recovery stopped due to Takeover, display end, revocation, user window,
    /// or process identity mismatch.
    Cancelled,
    /// No recoverable hidden windows existed.
    NoWindows,
}

fn select_hidden_recovery_windows(
    mut hidden: Vec<u32>,
    ax_status: Option<&ax::QuickWindows>,
) -> Vec<u32> {
    if let Some(status) = ax_status
        && !status.incomplete
    {
        let recoverable: std::collections::HashSet<u32> = status
            .windows
            .iter()
            .filter(|w| w.role != ax::QuickRole::Other)
            .map(|w| w.id)
            .collect();
        hidden.retain(|id| recoverable.contains(id));
    }
    hidden.sort_unstable();
    hidden
}

fn hidden_recovery_windows(pid: i32) -> Vec<u32> {
    let on_screen = cg::on_screen_ids();
    let hidden: Vec<u32> = cg::windows_of(pid)
        .into_iter()
        .filter(|w| w.layer == 0 && w.bounds.width > 40.0 && w.bounds.height > 40.0)
        .map(|w| w.target.window_id)
        .filter(|id| !on_screen.contains(id))
        .collect();
    let ax_status = ax::windows_quick_status(pid);
    select_hidden_recovery_windows(hidden, ax_status.as_ref())
}

/// True only when `outcome` moved every verified window cleanly, every moved
/// window sits inside `bounds` in WindowServer, the post-move AX status is
/// complete with zero `QuickRole::Undescribed` windows and zero
/// `QuickRole::Window` elements outside `allowed ∩ moved`, and every live
/// normal layer-0 WindowServer window of `pid` is in `allowed ∩ moved` unless
/// AX explicitly classified that exact window ID as `QuickRole::Other`.
/// Fails closed so process-wide `app::unhide(pid)` never exposes an unapproved,
/// unidentified, undescribed, or AX-lagging window on the user's screen.
pub(super) fn recovery_unhide_allowed(
    outcome: &ax::MoveAllOutcome,
    allowed: &std::collections::HashSet<u32>,
    frames: &[(u32, i64, Rect)],
    bounds: Rect,
    ax_status: Option<&ax::QuickWindows>,
) -> bool {
    if !outcome.is_complete() || !outcome.moved.iter().all(|id| allowed.contains(id)) {
        return false;
    }
    if !cg::all_windows_in_frames(&outcome.moved, frames, bounds) {
        return false;
    }
    let Some(status) = ax_status else {
        return false;
    };
    if status.incomplete {
        return false;
    }
    let ax_ok = status.windows.iter().all(|w| match w.role {
        ax::QuickRole::Other => true,
        ax::QuickRole::Window => allowed.contains(&w.id) && outcome.moved.contains(&w.id),
        ax::QuickRole::Undescribed => false,
    });
    if !ax_ok {
        return false;
    }
    let ax_other: std::collections::HashSet<u32> = status
        .windows
        .iter()
        .filter(|w| w.role == ax::QuickRole::Other)
        .map(|w| w.id)
        .collect();
    frames
        .iter()
        .filter(|(_, layer, frame)| *layer == 0 && frame.width > 40.0 && frame.height > 40.0)
        .all(|(wid, _, _)| {
            (allowed.contains(wid) && outcome.moved.contains(wid)) || ax_other.contains(wid)
        })
}

/// Evaluate recovery unhide eligibility by querying blocking AX IPC first and
/// refreshing WindowServer frames immediately afterward so a window appearing
/// during AX enumeration cannot escape both snapshots.
fn verify_recovery_unhide_with(
    bounds: Rect,
    allowed: &std::collections::HashSet<u32>,
    moved: &[u32],
    read_ax_status: impl FnOnce() -> Option<ax::QuickWindows>,
    read_frames: impl FnOnce() -> Vec<(u32, i64, Rect)>,
) -> bool {
    let outcome = ax::MoveAllOutcome {
        moved: moved.to_vec(),
        ..ax::MoveAllOutcome::default()
    };
    let ax_status = read_ax_status();
    let frames = read_frames();
    recovery_unhide_allowed(&outcome, allowed, &frames, bounds, ax_status.as_ref())
}

/// Re-query live AX window status first and WindowServer frames immediately
/// after inside the unhide worker before calling `app::unhide(pid)`.
pub(super) fn verify_recovery_unhide(
    pid: i32,
    bounds: Rect,
    allowed: &std::collections::HashSet<u32>,
    moved: &[u32],
) -> bool {
    verify_recovery_unhide_with(
        bounds,
        allowed,
        moved,
        || ax::windows_quick_status(pid),
        || {
            cg::windows_of(pid)
                .into_iter()
                .map(|w| (w.target.window_id, w.layer, w.bounds))
                .collect()
        },
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "hidden-app reveal threads launch ticket, display lifetime, pid, bounds, and launch start"
)]
pub(super) async fn show_hidden_if_valid(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    bounds: Rect,
    launched_at: Instant,
    cx: &mut AsyncApp,
) {
    let ids = off(cx, move || hidden_recovery_windows(pid)).await;
    if ids.is_empty() {
        return;
    }
    let targets: Vec<WindowTarget> = ids
        .into_iter()
        .map(|window_id| WindowTarget { pid, window_id })
        .collect();
    if !verify_hidden_targets(
        core,
        launch_id,
        id,
        lifetime,
        pid,
        launched_at,
        &targets,
        cx,
    )
    .await
    {
        return;
    }
    let Some(still_valid) = recovery_validity(core, launch_id, id, lifetime, pid, launched_at, cx)
    else {
        return;
    };
    let allowed: std::collections::HashSet<u32> = targets.iter().map(|t| t.window_id).collect();
    let deadline = Instant::now() + super::first_window::RECOVERY_PLACEMENT_BUDGET;
    off(cx, move || {
        if !still_valid() {
            return;
        }
        let _budget = crate::mac::claims::confirm_before(deadline);
        let outcome = ax::move_selected_into_if(pid, bounds, &allowed, &*still_valid);
        // AX reports its write before WindowServer lists the new frame. Show
        // the app only once every current eligible window is verified, moved
        // onto the display, and ownership still holds.
        if outcome.is_complete()
            && verify_recovery_unhide(pid, bounds, &allowed, &outcome.moved)
            && still_valid()
        {
            app::unhide(pid);
        }
    })
    .await;
}

fn recovery_validity(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    launched_at: Instant,
    cx: &mut AsyncApp,
) -> Option<super::first_window::ValidityCheck> {
    let (auth, forwarder) = core.update(cx, |c, _| {
        let d = c.displays.get(id)?;
        if !c.displays.is_same_live_display(id, lifetime) || d.takeover || !d.started.contains(&pid)
        {
            return None;
        }
        let req = c.launches.get(launch_id)?;
        let now_ms = c.elapsed_ms();
        if req.display_id != id
            || req.display_lifetime != lifetime
            || req.app.pid != Some(pid)
            || req.is_late_window_revoked()
            || req.late_window_deadline_ms.is_none_or(|dl| now_ms > dl)
        {
            return None;
        }
        Some((c.launch_auth(launch_id)?, c.forwarder(id)))
    })?;
    if !auth.is_valid() || forwarder.agent_stopped() {
        return None;
    }
    Some(auth.move_guard(forwarder, Some((pid, launched_at)), true))
}

/// Authorize a short placement grace deadline on `launch_id` when hidden
/// recovery triggers at `COLD_START` expiry, only if the request is still
/// non-revoked, awaiting a late window, and matches `(id, lifetime, pid)`.
fn authorize_hidden_recovery_window(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    cx: &mut AsyncApp,
) -> bool {
    core.update(cx, |c, _| {
        let Some(d) = c.displays.get(id) else {
            return false;
        };
        if !c.displays.is_same_live_display(id, lifetime) || d.takeover || !d.started.contains(&pid)
        {
            return false;
        }
        let Some(req) = c.launches.get(launch_id) else {
            return false;
        };
        if req.display_id != id
            || req.display_lifetime != lifetime
            || req.app.pid != Some(pid)
            || req.is_late_window_revoked()
            || !req.is_awaiting_late_window()
        {
            return false;
        }
        let grace_deadline = deadline_from_now(
            c,
            super::first_window::RECOVERY_PLACEMENT_BUDGET + std::time::Duration::from_millis(500),
        );
        let ok = c
            .launches
            .extend_late_window_deadline(launch_id, grace_deadline)
            .is_ok();
        c.sync_launch_auth(launch_id);
        ok
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "hidden-app recovery threads launch ticket, display lifetime, pid, start time, and baseline windows"
)]
pub(super) async fn recover_hidden_app(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    launched_at: Instant,
    seen: std::collections::HashSet<u32>,
    cx: &mut AsyncApp,
) -> HiddenRecoveryOutcome {
    if !authorize_hidden_recovery_window(core, launch_id, id, lifetime, pid, cx) {
        return HiddenRecoveryOutcome::Cancelled;
    }
    let ids = off(cx, move || hidden_recovery_windows(pid)).await;
    if ids.is_empty() {
        tracing::info!("launch: pid {pid} is hidden with no recoverable window");
        return HiddenRecoveryOutcome::NoWindows;
    }
    let targets: Vec<WindowTarget> = ids
        .into_iter()
        .map(|window_id| WindowTarget { pid, window_id })
        .collect();
    if !verify_hidden_targets(
        core,
        launch_id,
        id,
        lifetime,
        pid,
        launched_at,
        &targets,
        cx,
    )
    .await
    {
        return HiddenRecoveryOutcome::Cancelled;
    }
    let Some(still_valid) = recovery_validity(core, launch_id, id, lifetime, pid, launched_at, cx)
    else {
        return HiddenRecoveryOutcome::Cancelled;
    };
    if !off(cx, move || app::is_hidden(pid)).await {
        return HiddenRecoveryOutcome::Cancelled;
    }
    let allowed: std::collections::HashSet<u32> = targets.iter().map(|t| t.window_id).collect();
    tracing::info!(
        "launch: pid {pid} is hidden at its placement deadline; placing verified windows {targets:?}"
    );
    let placed = super::first_window::show_on_display(
        super::first_window::ShowOnDisplay {
            pid,
            bounds: cg::display_bounds(id),
            display: id,
            before: seen,
            only_windows: Some(allowed),
            tabs: crate::mac::catch::TabGuard::default(),
            attempts: super::first_window::RECOVERY_PLACEMENT_ATTEMPTS,
            budget: super::first_window::RECOVERY_PLACEMENT_BUDGET,
        },
        None,
        still_valid,
        cx,
    )
    .await;
    finish_hidden_recovery(core, launch_id, id, lifetime, pid, &targets, placed, cx).await
}

#[expect(
    clippy::too_many_arguments,
    reason = "verifies all candidate hidden windows against ADR 0007 and live process identity"
)]
async fn verify_hidden_targets(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    launched_at: Instant,
    targets: &[WindowTarget],
    cx: &mut AsyncApp,
) -> bool {
    let all_targets: Vec<WindowTarget> = off(cx, move || {
        cg::windows_of(pid)
            .into_iter()
            .filter(|w| w.layer == 0 && w.bounds.width > 40.0 && w.bounds.height > 40.0)
            .map(|w| WindowTarget {
                pid,
                window_id: w.target.window_id,
            })
            .collect()
    })
    .await;
    for target in &all_targets {
        if windows::is_users(target.window_id) || !still_agents(core, id, *target, cx) {
            tracing::info!(
                "launch: pid {pid} is hidden, but at least one window is the user's; left alone"
            );
            return false;
        }
    }
    let bounds = cg::display_bounds(id);
    let (live_process, activity) = off(cx, move || {
        (
            app::process_identity(pid),
            crate::mac::catch::probe_activity(id, pid, bounds, None, launched_at),
        )
    })
    .await;
    for target in targets {
        let verdict = evaluate_late_window_on_core(
            core,
            launch_id,
            LateWindowCheck {
                display_id: id,
                display_lifetime: lifetime,
                pid,
                live_process: live_process.clone(),
                window_id: target.window_id,
                activity: LateWindowActivity::from_tuple(activity),
                document_matches: None,
            },
            cx,
        );
        if let LateWindowVerdict::Reject(why) = verdict {
            tracing::info!(
                "launch {launch_id}: rejecting hidden recovery window {} of pid {pid}: {why:?}",
                target.window_id
            );
            return false;
        }
    }
    true
}

/// Restrict moved window IDs strictly to those that were both verified before
/// recovery and actually placed on the display, sorted and deduplicated.
fn confirmed_recovery_windows(verified: &[WindowTarget], moved: &[u32]) -> Vec<u32> {
    let allowed: std::collections::HashSet<u32> = verified.iter().map(|t| t.window_id).collect();
    let mut confirmed: Vec<u32> = moved
        .iter()
        .copied()
        .filter(|id| allowed.contains(id))
        .collect();
    confirmed.sort_unstable();
    confirmed.dedup();
    confirmed
}

/// Filter live AX candidate window IDs strictly to the verified recovery set.
#[cfg(test)]
fn filter_verified_move_ids(candidates: &[u32], verified: &[WindowTarget]) -> Vec<u32> {
    let allowed: std::collections::HashSet<u32> = verified.iter().map(|t| t.window_id).collect();
    candidates
        .iter()
        .copied()
        .filter(|id| allowed.contains(id))
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "commits hidden-recovery claim and confirms coordinator outcome"
)]
async fn finish_hidden_recovery(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    targets: &[WindowTarget],
    placed: super::first_window::Placement,
    cx: &mut AsyncApp,
) -> HiddenRecoveryOutcome {
    let (pending, to_claim): (bool, Vec<WindowTarget>) = match placed {
        super::first_window::Placement::Cancelled => {
            if let Ok(intervention) = classify_cancellation(core, launch_id, id, lifetime, cx) {
                note_user_intervened_on_core(core, launch_id, intervention, cx);
            }
            return HiddenRecoveryOutcome::Cancelled;
        }
        super::first_window::Placement::Incomplete { .. } => (true, targets.to_vec()),
        super::first_window::Placement::Complete(moved) => {
            let confirmed = confirmed_recovery_windows(targets, &moved);
            if confirmed.is_empty() {
                return HiddenRecoveryOutcome::NoWindows;
            }
            (
                false,
                confirmed
                    .into_iter()
                    .map(|window_id| WindowTarget { pid, window_id })
                    .collect(),
            )
        }
    };
    let live_process = off(cx, move || app::process_identity(pid)).await;
    let claimed = core.update(cx, |c, _| {
        if !c.displays.is_same_live_display(id, lifetime)
            || c.displays
                .get(id)
                .is_none_or(|d| d.takeover || !d.started.contains(&pid))
        {
            return false;
        }
        let Some(req) = c.launches.get(launch_id) else {
            return false;
        };
        if req.is_late_window_revoked()
            || !c
                .launch_auth(launch_id)
                .is_some_and(|a| a.is_valid() && a.matches_live_process(live_process.as_ref()))
        {
            return false;
        }
        let origin = c.displays.adopted_origin(id, pid);
        for target in &to_claim {
            let recorded = c
                .displays
                .get(id)
                .is_some_and(|d| d.records.contains_key(&target.window_id));
            if !recorded {
                _ = c.displays.claim_on(id, *target, origin, None);
            }
            if let Some(d) = c.displays.get_mut(id) {
                _ = d.set_pending_recovery(target.window_id, pending);
            }
        }
        true
    });
    if !claimed {
        return HiddenRecoveryOutcome::Cancelled;
    }
    if pending {
        return HiddenRecoveryOutcome::Pending;
    }
    let confirmed: Vec<u32> = to_claim.iter().map(|t| t.window_id).collect();
    for &wid in &confirmed {
        confirm_late_window_on_core(core, launch_id, wid, cx);
    }
    HiddenRecoveryOutcome::Placed(confirmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quick(id: u32, role: ax::QuickRole) -> ax::QuickWindow {
        ax::QuickWindow {
            id,
            frame: None,
            described: role == ax::QuickRole::Window,
            role,
        }
    }

    #[test]
    fn hidden_recovery_keeps_undescribed_and_incomplete_ax_windows() {
        let undescribed = ax::QuickWindows {
            windows: vec![quick(11, ax::QuickRole::Undescribed)],
            incomplete: false,
        };
        assert_eq!(
            select_hidden_recovery_windows(vec![11, 99], Some(&undescribed)),
            vec![11]
        );

        let incomplete = ax::QuickWindows {
            windows: Vec::new(),
            incomplete: true,
        };
        assert_eq!(
            select_hidden_recovery_windows(vec![22, 11], Some(&incomplete)),
            vec![11, 22]
        );

        assert_eq!(
            select_hidden_recovery_windows(vec![22, 11], None),
            vec![11, 22]
        );

        let mixed = ax::QuickWindows {
            windows: vec![
                quick(10, ax::QuickRole::Window),
                quick(20, ax::QuickRole::Other),
            ],
            incomplete: false,
        };
        assert_eq!(
            select_hidden_recovery_windows(vec![30, 20, 10], Some(&mixed)),
            vec![10]
        );
    }

    #[test]
    fn hidden_recovery_restricts_moves_and_confirmation_to_verified_placed_ids() {
        use agent_screen_model::launch::{
            LaunchApp, LaunchCoordinator, LaunchMode, LaunchSpec, PendingReason,
        };

        let verified = vec![
            WindowTarget {
                pid: 420,
                window_id: 101,
            },
            WindowTarget {
                pid: 420,
                window_id: 102,
            },
        ];

        // Newly appearing sibling window 999 after snapshot verification is excluded from AX moves.
        let current_ax_windows = vec![101, 999];
        let allowed_moves = filter_verified_move_ids(&current_ax_windows, &verified);
        assert_eq!(allowed_moves, vec![101]);

        // Even if an unapproved ID (999) appeared in moved output or verified 102 disappeared
        // before placement, confirmation includes ONLY verified + actually placed IDs.
        let confirmed = confirmed_recovery_windows(&verified, &[999, 101, 101]);
        assert_eq!(confirmed, vec![101]);

        // Only confirmed verified IDs are recorded on LaunchCoordinator.
        let mut coord = LaunchCoordinator::new();
        let launch_id = coord
            .try_begin(
                LaunchSpec {
                    display_id: 4,
                    display_lifetime: 1,
                    session_key: Some("s1".into()),
                    app: LaunchApp {
                        name: "WeCom".into(),
                        path: Some("/Applications/WeCom.app".into()),
                        bundle_id: Some("com.tencent.WeWorkMac".into()),
                        pid: None,
                    },
                    target: None,
                    mode: LaunchMode::ColdStart,
                    requested_args_or_env: false,
                },
                1_000,
            )
            .unwrap();
        coord
            .bind_process(launch_id, 420, None, false, LaunchMode::ColdStart)
            .unwrap();
        coord
            .finish_pending(launch_id, PendingReason::StillStarting, Some(31_000), None)
            .unwrap();
        for wid in &confirmed {
            coord.confirm_late_window(launch_id, *wid, 31_200).unwrap();
        }
        assert_eq!(coord.get(launch_id).unwrap().adopted_windows, vec![101]);
    }

    #[test]
    fn hidden_recovery_skips_unhide_when_unverified_or_unidentified_window_present() {
        use std::collections::HashSet;

        let bounds = Rect::new(1728.0, 0.0, 1280.0, 800.0);
        let on_display = Rect::new(1900.0, 100.0, 800.0, 600.0);
        let allowed = HashSet::from([101]);
        let frames = vec![(101, 0, on_display)];

        let with_unapproved = ax::MoveAllOutcome {
            moved: vec![101],
            unapproved: 1,
            ..ax::MoveAllOutcome::default()
        };
        let complete_ax = ax::QuickWindows {
            windows: vec![quick(101, ax::QuickRole::Window)],
            incomplete: false,
        };
        assert!(!recovery_unhide_allowed(
            &with_unapproved,
            &allowed,
            &frames,
            bounds,
            Some(&complete_ax),
        ));

        let clean = ax::MoveAllOutcome {
            moved: vec![101],
            ..ax::MoveAllOutcome::default()
        };
        for status in [
            ax::QuickWindows {
                windows: vec![
                    quick(101, ax::QuickRole::Window),
                    quick(999, ax::QuickRole::Window),
                ],
                incomplete: false,
            },
            ax::QuickWindows {
                windows: vec![
                    quick(101, ax::QuickRole::Window),
                    quick(998, ax::QuickRole::Undescribed),
                ],
                incomplete: false,
            },
            ax::QuickWindows {
                windows: vec![quick(101, ax::QuickRole::Undescribed)],
                incomplete: false,
            },
            ax::QuickWindows {
                windows: vec![quick(101, ax::QuickRole::Window)],
                incomplete: true,
            },
        ] {
            assert!(!recovery_unhide_allowed(
                &clean,
                &allowed,
                &frames,
                bounds,
                Some(&status),
            ));
        }
        assert!(!recovery_unhide_allowed(
            &clean, &allowed, &frames, bounds, None,
        ));

        let complete_with_other = ax::QuickWindows {
            windows: vec![
                quick(101, ax::QuickRole::Window),
                quick(200, ax::QuickRole::Other),
            ],
            incomplete: false,
        };
        assert!(recovery_unhide_allowed(
            &clean,
            &allowed,
            &frames,
            bounds,
            Some(&complete_with_other),
        ));
    }

    #[test]
    fn hidden_recovery_skips_unhide_when_windowserver_has_ax_lagging_normal_window() {
        use std::cell::Cell;
        use std::collections::HashSet;

        let bounds = Rect::new(1728.0, 0.0, 1280.0, 800.0);
        let on_display = Rect::new(1900.0, 100.0, 800.0, 600.0);
        let on_user_screen = Rect::new(100.0, 100.0, 800.0, 600.0);
        let allowed = HashSet::from([101]);
        let clean = ax::MoveAllOutcome {
            moved: vec![101],
            ..ax::MoveAllOutcome::default()
        };
        let frames_with_lagging = vec![(101, 0, on_display), (999, 0, on_user_screen)];

        // AX lags and reports only approved window 101 while WindowServer already
        // lists normal layer-0 window 999: fail closed and skip process-wide unhide.
        let ax_lagging = ax::QuickWindows {
            windows: vec![quick(101, ax::QuickRole::Window)],
            incomplete: false,
        };
        assert!(!recovery_unhide_allowed(
            &clean,
            &allowed,
            &frames_with_lagging,
            bounds,
            Some(&ax_lagging),
        ));

        // Once AX explicitly classifies exact window ID 999 as QuickRole::Other,
        // unhide is permitted.
        let ax_classified_other = ax::QuickWindows {
            windows: vec![
                quick(101, ax::QuickRole::Window),
                quick(999, ax::QuickRole::Other),
            ],
            incomplete: false,
        };
        assert!(recovery_unhide_allowed(
            &clean,
            &allowed,
            &frames_with_lagging,
            bounds,
            Some(&ax_classified_other),
        ));

        // AX IPC must run BEFORE WindowServer frame refresh so a window created
        // during AX enumeration is observed by WindowServer and blocks unhide.
        let ax_finished = Cell::new(false);
        let allowed_unhide = verify_recovery_unhide_with(
            bounds,
            &allowed,
            &[101],
            || {
                ax_finished.set(true);
                Some(ax_lagging)
            },
            || {
                assert!(
                    ax_finished.get(),
                    "WindowServer snapshot must run after AX quick status"
                );
                frames_with_lagging.clone()
            },
        );
        assert!(!allowed_unhide);
    }
}
