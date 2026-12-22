//! Open and Save panels that go home with their app as a display ends
//! (#700, `agent_screen_model::hosted_panel`). The panel has no record of
//! its own, or an agent's one: it becomes a Handover here, so its return
//! and its failure show in the `end_display` result like its app's.

use super::transaction::{EndWaiters, log_transition};
use super::{Core, ReturnCtx, TargetStep};
use crate::mac::windows;
use crate::model::{DisplayId, Displays, EndReason, Home, Origin, WindowId, WindowTarget};
use agent_screen_model::end_transaction::{EndTransactions, HandoverReturnState};
use agent_screen_model::hosted_panel::{self, Departure, HostOutcome, HostedPanel};
use agent_screen_model::transit::{Dest, ReturnCause, dest};
use futures::channel::oneshot;
use gpui::{AsyncApp, Entity, WeakEntity};

/// A panel and the Handovers it goes home with; None for one that stays
/// with a window for review.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PanelReturn {
    pub(crate) panel: HostedPanel,
    pub(crate) hosts: Option<Vec<WindowTarget>>,
}

pub(super) fn pids(targets: &[WindowTarget]) -> Vec<i32> {
    let mut pids: Vec<i32> = targets.iter().map(|t| t.pid).collect();
    pids.sort_unstable();
    pids.dedup();
    pids
}

/// The panels on display `id` of the apps `targets` belong to, and those an
/// earlier look `found` that may have followed their window since.
pub(super) async fn probe(
    id: DisplayId,
    targets: &[WindowTarget],
    found: Vec<HostedPanel>,
    cx: &AsyncApp,
) -> Vec<HostedPanel> {
    let pids = pids(targets);
    let shown = cx
        .background_executor()
        .spawn(async move { windows::hosted_panels_on(id, &pids) })
        .await;
    with_found(shown, found)
}

/// `shown`, and each panel of `found` it no longer has.
pub(crate) fn with_found(mut shown: Vec<HostedPanel>, found: Vec<HostedPanel>) -> Vec<HostedPanel> {
    for panel in found {
        if !shown.iter().any(|p| p.target == panel.target) {
            shown.push(panel);
        }
    }
    shown
}

/// The Handovers of an end that `in_flight` moves for the user's own Take
/// Back, other than `targets`.
pub(crate) fn taken_back_in(
    end_transactions: &EndTransactions,
    (id, lifetime): (DisplayId, u64),
    in_flight: &[WindowId],
    targets: &[WindowTarget],
) -> Vec<WindowTarget> {
    let Some(tx) = end_transactions.get(id, lifetime) else {
        return Vec::new();
    };
    in_flight
        .iter()
        .filter_map(|w| tx.handovers.get(w))
        .filter(|h| h.state.is_returning())
        .map(|h| h.target)
        .filter(|t| !targets.contains(t))
        .collect()
}

/// Each of `panels` with the Handovers of the end that host it. A window a
/// Window Turn takes elsewhere hosts none. A window display `id` records is
/// beside its app's panels, whether or not macOS lists it.
pub(crate) fn with_hosts<H>(
    displays: &Displays<H>,
    end_transactions: &EndTransactions,
    (id, lifetime): (DisplayId, u64),
    panels: Vec<HostedPanel>,
) -> Vec<PanelReturn> {
    let leaving = displays.turn_leaving(id);
    let recorded: Vec<WindowTarget> = displays
        .get(id)
        .into_iter()
        .flat_map(|d| d.records.values())
        .map(|r| r.target)
        .collect();
    let returning: Vec<WindowTarget> = end_transactions
        .get(id, lifetime)
        .into_iter()
        .flat_map(|tx| tx.handovers.values())
        .filter(|h| {
            !matches!(
                h.state,
                HandoverReturnState::Returning {
                    deferred_for_turn: true
                }
            )
        })
        .map(|h| h.target)
        .filter(|t| !leaving.contains(&t.window_id))
        .collect();
    let targets: Vec<WindowTarget> = panels.iter().map(|p| p.target).collect();
    panels
        .into_iter()
        .map(|mut panel| {
            for t in &recorded {
                if t.pid == panel.target.pid
                    && !targets.contains(t)
                    && !panel.beside.contains(&t.window_id)
                {
                    panel.beside.push(t.window_id);
                }
            }
            let returning: Vec<WindowTarget> = returning
                .iter()
                .copied()
                .filter(|t| *t == panel.target || !targets.contains(t))
                .collect();
            let hosts = hosted_panel::hosts(&panel, &returning);
            PanelReturn { panel, hosts }
        })
        .collect()
}

/// Whether `target` is an open panel that goes home, or a host of one.
pub(super) fn waits_on_panel(target: WindowTarget, panels: &[PanelReturn]) -> bool {
    panels.iter().any(|p| {
        p.hosts
            .as_ref()
            .is_some_and(|hosts| p.panel.target == target || hosts.contains(&target))
    })
}

/// Where a panel goes: the home of its first host, whether that still waits
/// or the user took it back.
fn panel_home<H>(
    displays: &Displays<H>,
    id: DisplayId,
    hosts: &[WindowTarget],
    size: (f64, f64),
) -> Option<Home> {
    let d = displays.get(id)?;
    hosts
        .iter()
        .find_map(|t| {
            d.records
                .get(&t.window_id)
                .or_else(|| d.returned_records.get(&t.window_id))
                .and_then(|r| r.home.as_ref())
        })
        .map(|host| hosted_panel::home(host, size))
}

/// Make each of `panels` that goes home a Handover on ended display `id`
/// whose return the end waits for, and give `targets` with them in the order
/// they return. Left as it is: a panel already `attempted`, taken back or
/// given away, one an earlier return of this end holds, or one another
/// display holds or a Window Turn moves.
pub(crate) fn claim_panels_in<H>(
    displays: &mut Displays<H>,
    end_transactions: &mut EndTransactions,
    (id, lifetime): (DisplayId, u64),
    targets: &[WindowTarget],
    panels: &[PanelReturn],
    attempted: impl Fn(WindowId) -> bool,
) -> Vec<WindowTarget> {
    let returns = displays.get(id).is_some_and(|d| {
        d.lifetime == lifetime && d.ended.is_some_and(EndReason::returns_handovers)
    });
    if !returns {
        return targets.to_vec();
    }
    let leaving = displays.turn_leaving(id);
    let mut claimed = Vec::new();
    for PanelReturn { panel, hosts } in panels {
        let Some(hosts) = hosts else {
            continue;
        };
        let window = panel.target.window_id;
        let held = end_transactions
            .get(id, lifetime)
            .is_some_and(|tx| tx.handovers.contains_key(&window))
            && !targets.contains(&panel.target);
        let free = displays
            .get(id)
            .is_some_and(|d| !d.returned.contains(&window) && !d.given.contains(&window))
            && displays.recorded_display_of(window).is_none_or(|d| d == id)
            && !leaving.contains(&window)
            && !held
            && !attempted(window);
        if !free {
            continue;
        }
        let home = panel_home(displays, id, hosts, panel.size);
        // Adopted as a Handover while the agent worked, it has no home.
        if let Some(record) = displays
            .get_mut(id)
            .and_then(|d| d.records.get_mut(&window))
            && record.home.is_none()
        {
            record.home.clone_from(&home);
        }
        displays.claim_on(id, panel.target, Origin::HandedOver, home);
        log_transition(
            id,
            lifetime,
            "track_deferred_handover",
            end_transactions.track_deferred_handover(
                id,
                lifetime,
                panel.target,
                Some(panel.app.clone()),
            ),
        );
        log_transition(
            id,
            lifetime,
            "begin_returning",
            end_transactions.begin_returning(id, lifetime, window),
        );
        claimed.push(panel.target);
    }
    hosted_panel::return_order(targets, &claimed)
}

/// What became of the hosts of `panel` on ended display `id` so far.
pub(crate) fn host_outcome_in(
    end_transactions: &EndTransactions,
    (id, lifetime): (DisplayId, u64),
    panel: &PanelReturn,
) -> HostOutcome {
    let (Some(tx), Some(hosts)) = (end_transactions.get(id, lifetime), &panel.hosts) else {
        return HostOutcome::Stayed;
    };
    hosted_panel::host_outcome(
        hosts
            .iter()
            .map(|t| tx.handovers.get(&t.window_id).map(|h| &h.state)),
    )
}

/// A signal for the next settled return of the end, while a host of `panel`
/// is still on its way.
pub(crate) fn host_waiter_in(
    end_transactions: &EndTransactions,
    waiters: &mut EndWaiters,
    (id, lifetime): (DisplayId, u64),
    panel: &PanelReturn,
) -> Option<oneshot::Receiver<()>> {
    if host_outcome_in(end_transactions, (id, lifetime), panel) != HostOutcome::Pending {
        return None;
    }
    let (tx, rx) = oneshot::channel();
    waiters.entry((id, lifetime)).or_default().push(tx);
    Some(rx)
}

/// A return of the end settled: every panel that waits looks again.
pub(crate) fn wake_hosts_in(waiters: &mut EndWaiters, id: DisplayId, lifetime: u64) {
    for waiter in waiters.remove(&(id, lifetime)).unwrap_or_default() {
        waiter.send(()).ok();
    }
}

impl Core {
    pub(super) fn claim_hosted_panels(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        targets: &[WindowTarget],
        panels: Vec<HostedPanel>,
    ) -> (Vec<WindowTarget>, Vec<PanelReturn>) {
        let panels = with_hosts(
            &self.displays,
            &self.end_transactions,
            (id, lifetime),
            panels,
        );
        let attempted = &self.attempted_end_handovers;
        let ordered = claim_panels_in(
            &mut self.displays,
            &mut self.end_transactions,
            (id, lifetime),
            targets,
            &panels,
            |w| attempted.contains(&(id, lifetime, w)),
        );
        for PanelReturn { panel, hosts } in &panels {
            tracing::info!(
                "display {id}: Open or Save panel {} has {} returning host(s), attached to {:?}",
                panel.target.window_id,
                hosts.as_ref().map_or(0, Vec::len),
                panel.attached
            );
        }
        (ordered, panels)
    }

    /// Claim the panels a look `found` for `targets`, before a host among them
    /// settles. Gives the claimed ones.
    pub(super) fn claim_found_panels(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        targets: &[WindowTarget],
        found: &[HostedPanel],
    ) -> Vec<WindowTarget> {
        let (mut claimed, _) = self.claim_hosted_panels(id, lifetime, targets, found.to_vec());
        claimed.retain(|t| !targets.contains(t));
        claimed
    }

    /// The panel left ended display `id` with its app's window: the user's
    /// again, with nothing to move.
    fn panel_followed(&mut self, id: DisplayId, lifetime: u64, target: WindowTarget) {
        let window = target.window_id;
        if self
            .displays
            .get(id)
            .is_some_and(|d| d.lifetime == lifetime && d.handovers().contains(&target))
        {
            self.attempted_end_handovers.insert((id, lifetime, window));
            self.displays.give_back(id, target);
            self.confirm_end_handover_returned(id, lifetime, window);
            tracing::info!("display {id}: panel {window} went home with its app's window");
        } else {
            self.reconcile_ineligible_end_handover(id, lifetime, window);
        }
    }

    /// The panel stays on ended display `id`, a Handover still.
    fn panel_stayed(&mut self, ctx: &ReturnCtx, window: WindowId, reason: String) {
        self.attempted_end_handovers
            .insert((ctx.id, ctx.lifetime, window));
        self.fail_end_handover(ctx.id, ctx.lifetime, window, reason);
    }

    /// Whether one of `targets` returns to the Transit Display, not home.
    pub(super) fn wants_transit(
        &self,
        id: DisplayId,
        targets: &[WindowTarget],
        panels: &[PanelReturn],
    ) -> bool {
        self.displays.transit.enabled
            && targets
                .iter()
                .filter(|t| !waits_on_panel(**t, panels))
                .any(|t| {
                    let home = self
                        .displays
                        .get(id)
                        .and_then(|d| d.records.get(&t.window_id))
                        .and_then(|r| r.home.as_ref());
                    dest(true, ReturnCause::SessionStopped, home, true) == Dest::Transit
                })
    }
}

/// Wait until a host of `panel` left the display, or all stayed.
pub(super) async fn hosts_settled(
    this: &WeakEntity<Core>,
    ctx: &ReturnCtx,
    panel: &PanelReturn,
    cx: &mut AsyncApp,
) {
    let end = (ctx.id, ctx.lifetime);
    while let Ok(Some(settled)) = this.update(cx, |core, _| {
        host_waiter_in(
            &core.end_transactions,
            &mut core.end_host_waiters,
            end,
            panel,
        )
    }) {
        settled.await.ok();
    }
}

/// Return `panel` after its app's own windows. An app that stayed keeps its
/// panel beside it. A panel that stays alone, or that macOS stops placing,
/// leaves the user an app that takes no input: the Viewer opens on it.
pub(super) async fn run_one_return(
    this: &WeakEntity<Core>,
    core: &Entity<Core>,
    ctx: &ReturnCtx,
    returning: &PanelReturn,
    cx: &mut AsyncApp,
) -> TargetStep {
    let (id, lifetime, target) = (ctx.id, ctx.lifetime, returning.panel.target);
    let Ok(hosts) = this.update(cx, |core, _| {
        let hosts = host_outcome_in(&core.end_transactions, (id, lifetime), returning);
        if hosts == HostOutcome::Stayed {
            core.panel_stayed(ctx, target.window_id, super::STAYED.into());
        }
        hosts
    }) else {
        return TargetStep::Done;
    };
    match hosts {
        HostOutcome::Left => {}
        HostOutcome::Pending => return TargetStep::HostMoves,
        HostOutcome::Stayed => return TargetStep::Stayed,
    }
    let departure = cx
        .background_executor()
        .spawn(async move { windows::departure(id, target) })
        .await;
    let step = match departure {
        Departure::Left => {
            windows::forget_seen(target.window_id);
            this.update(cx, |core, _| core.panel_followed(id, lifetime, target))
                .ok();
            TargetStep::Done
        }
        Departure::Here => super::run_one_handover_return(this, core, ctx, target, cx).await,
        Departure::Unknown => {
            tracing::warn!(
                "display {id}: panel {} is on no display macOS lists; it stays a Handover",
                target.window_id
            );
            this.update(cx, |core, _| {
                let reason = hosted_panel::unconfirmed(&returning.panel.app);
                core.panel_stayed(ctx, target.window_id, reason);
            })
            .ok();
            TargetStep::Stayed
        }
    };
    let in_review = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .is_some_and(|d| d.lifetime == lifetime && d.is_ended())
    });
    if step == TargetStep::Stayed && in_review {
        crate::core::hooks::open_review_viewer(id, cx);
    }
    step
}

#[cfg(test)]
mod tests;
