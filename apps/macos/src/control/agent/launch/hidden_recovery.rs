//! Hidden-app recovery during cold-start late-window watching.

use super::super::windows::strays::still_agents;
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use gpui::{AsyncApp, Entity};
use std::time::Instant;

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

pub(super) async fn show_hidden_if_valid(
    core: &Entity<Core>,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    bounds: Rect,
    launched_at: Instant,
    cx: &mut AsyncApp,
) {
    let Some(still_valid) = recovery_validity(core, id, lifetime, pid, launched_at, cx) else {
        return;
    };
    let deadline = Instant::now() + super::first_window::RECOVERY_PLACEMENT_BUDGET;
    off(cx, move || {
        if !still_valid() {
            return;
        }
        let _budget = crate::mac::claims::confirm_before(deadline);
        let outcome = ax::move_all_into_if(pid, bounds, &*still_valid);
        // AX reports its write before WindowServer lists the new frame. Show
        // the app only once every eligible window moved onto the display and
        // ownership still holds.
        if outcome.is_complete() && cg::ax_windows_in(pid, bounds, &outcome.moved) && still_valid()
        {
            app::unhide(pid);
        }
    })
    .await;
}

fn recovery_validity(
    core: &Entity<Core>,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    launched_at: Instant,
    cx: &mut AsyncApp,
) -> Option<super::first_window::ValidityCheck> {
    let (live_flag, forwarder) = core.update(cx, |c, _| {
        let d = c.displays.get(id)?;
        if !c.displays.is_same_live_display(id, lifetime) || d.takeover || !d.started.contains(&pid)
        {
            return None;
        }
        Some((c.live_flag(id, lifetime)?, c.forwarder(id)))
    })?;
    if forwarder.agent_stopped() {
        return None;
    }
    Some(std::sync::Arc::new(move || {
        live_flag.load(std::sync::atomic::Ordering::Acquire)
            && !forwarder.agent_stopped()
            && !crate::mac::catch::user_acted_since(pid, launched_at)
    }))
}

pub(super) async fn recover_hidden_app(
    core: &Entity<Core>,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    launched_at: Instant,
    seen: std::collections::HashSet<u32>,
    cx: &mut AsyncApp,
) {
    if recovery_validity(core, id, lifetime, pid, launched_at, cx).is_none() {
        return;
    }
    let ids = off(cx, move || hidden_recovery_windows(pid)).await;
    if ids.is_empty() {
        tracing::info!("launch: pid {pid} is hidden with no recoverable window");
        return;
    }
    let targets: Vec<WindowTarget> = ids
        .into_iter()
        .map(|window_id| WindowTarget { pid, window_id })
        .collect();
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
            return;
        }
    }
    let Some(still_valid) = recovery_validity(core, id, lifetime, pid, launched_at, cx) else {
        return;
    };
    if !off(cx, move || app::is_hidden(pid)).await
        || off(cx, move || {
            crate::mac::catch::user_acted_since(pid, launched_at)
        })
        .await
    {
        return;
    }
    tracing::info!(
        "launch: pid {pid} is hidden at its placement deadline; placing windows {targets:?}"
    );
    let placed = super::first_window::show_on_display(
        super::first_window::ShowOnDisplay {
            pid,
            bounds: cg::display_bounds(id),
            display: id,
            before: seen,
            tabs: crate::mac::catch::TabGuard::default(),
            attempts: super::first_window::RECOVERY_PLACEMENT_ATTEMPTS,
            budget: super::first_window::RECOVERY_PLACEMENT_BUDGET,
        },
        None,
        still_valid,
        cx,
    )
    .await;
    if placed == super::first_window::Placement::Cancelled {
        return;
    }
    let pending = matches!(placed, super::first_window::Placement::Incomplete { .. });
    core.update(cx, |c, _| {
        if !c.displays.is_same_live_display(id, lifetime)
            || c.displays
                .get(id)
                .is_none_or(|d| d.takeover || !d.started.contains(&pid))
        {
            return;
        }
        let origin = c.displays.adopted_origin(id, pid);
        for target in &targets {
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
    });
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
}
