//! Open and Save panels that go home with their app as a display ends
//! (#700, `agent_screen_model::hosted_panel`). The panel has no record of
//! its own, or an agent's one: it becomes a Handover here, so its return
//! and its failure show in the `end_display` result like its app's.

use super::transaction::{EndWaiters, log_transition};
use super::{Core, ReturnCtx, TargetStep};
use crate::mac::windows;
use crate::model::{DisplayId, Displays, EndReason, Home, Origin, Record, WindowId, WindowTarget};
use agent_screen_model::end_transaction::{EndTransactions, HandoverReturnState, ReviewWindow};
use agent_screen_model::hosted_panel::{
    self, Attached, Departure, HostOutcome, HostedPanel, Hosts,
};
use agent_screen_model::transit::{Dest, ReturnCause, dest};
use futures::channel::oneshot;
use gpui::{AsyncApp, Entity, WeakEntity};
use rustc_hash::FxHashMap;

/// A panel and the Handovers it goes home with; None for one that stays
/// with a window that does.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PanelReturn {
    pub(crate) panel: HostedPanel,
    pub(crate) hosts: Option<Hosts>,
}

/// What display and end knew of a panel before the end claimed it, for one
/// that stays.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Unclaimed {
    record: Option<Record>,
    /// Its entry for review. One the end listed none for gets one: a Handover
    /// already, or a panel that opened after the end's look.
    review: ReviewWindow,
}

impl Unclaimed {
    fn of<H>(
        displays: &Displays<H>,
        end_transactions: &EndTransactions,
        (id, lifetime): (DisplayId, u64),
        target: WindowTarget,
        app: Option<&str>,
    ) -> Self {
        let window = target.window_id;
        let display = displays.get(id);
        let record = display.and_then(|d| d.records.get(&window).cloned());
        let tx = end_transactions.get(id, lifetime);
        let listed = tx.and_then(|tx| tx.review_windows.iter().find(|r| r.window_id == window));
        let review = listed.cloned().unwrap_or_else(|| {
            let tracked = tx.and_then(|tx| tx.handovers.get(&window)?.app.clone());
            let origin = match &record {
                Some(record) => record.origin.as_str(),
                None if display.is_some_and(|d| d.started.contains(&target.pid)) => "launched",
                None => "unknown",
            };
            ReviewWindow {
                window_id: window,
                app: tracked.or_else(|| app.map(Into::into)),
                origin: origin.into(),
                disposition: record.as_ref().and_then(|r| r.disposition),
                off_screen: None,
            }
        });
        Self { record, review }
    }
}

pub(crate) type PanelClaims = FxHashMap<(DisplayId, u64, WindowId), Unclaimed>;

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

/// Each of `panels` with the Handovers of the end that host it. One that
/// could not return, or that a Window Turn takes elsewhere, hosts none. It
/// may still be a panel's parent, as may any window display `id` records,
/// whether or not macOS lists it: each is beside its app's panels.
pub(crate) fn with_hosts<H>(
    displays: &Displays<H>,
    end_transactions: &EndTransactions,
    (id, lifetime): (DisplayId, u64),
    panels: Vec<HostedPanel>,
) -> Vec<PanelReturn> {
    let leaving = displays.turn_leaving(id);
    let (returning, staying): (Vec<_>, Vec<_>) = end_transactions
        .get(id, lifetime)
        .into_iter()
        .flat_map(|tx| tx.handovers.values())
        .partition(|h| {
            !leaving.contains(&h.target.window_id)
                && !matches!(
                    h.state,
                    HandoverReturnState::Failed { .. }
                        | HandoverReturnState::Returning {
                            deferred_for_turn: true
                        }
                )
        });
    let returning: Vec<WindowTarget> = returning.iter().map(|h| h.target).collect();
    let known: Vec<WindowTarget> = displays
        .get(id)
        .into_iter()
        .flat_map(|d| d.records.values())
        .map(|r| r.target)
        .chain(staying.iter().map(|h| h.target))
        .collect();
    let targets: Vec<WindowTarget> = panels.iter().map(|p| p.target).collect();
    panels
        .into_iter()
        .map(|mut panel| {
            for t in &known {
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
            .is_some_and(|hosts| p.panel.target == target || hosts.windows().contains(&target))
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
/// display holds or a Window Turn moves. `claims` keeps what
/// `release_panel_in` puts back. One that stays with its window is listed for
/// review, though it may have opened after the end's look.
pub(crate) fn claim_panels_in<H>(
    displays: &mut Displays<H>,
    end_transactions: &mut EndTransactions,
    claims: &mut PanelClaims,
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
        let window = panel.target.window_id;
        let tx = end_transactions.get(id, lifetime);
        let tracked = tx.is_some_and(|tx| tx.handovers.contains_key(&window));
        let free = displays
            .get(id)
            .is_some_and(|d| !d.returned.contains(&window) && !d.given.contains(&window))
            && displays.recorded_display_of(window).is_none_or(|d| d == id)
            && !leaving.contains(&window)
            && (!tracked || targets.contains(&panel.target))
            && !attempted(window);
        if !free {
            continue;
        }
        let as_found = |displays: &Displays<H>, end_transactions: &EndTransactions| {
            let app = Some(panel.app.as_str());
            Unclaimed::of(
                displays,
                end_transactions,
                (id, lifetime),
                panel.target,
                app,
            )
        };
        let Some(hosts) = hosts else {
            if !tracked {
                let review = as_found(displays, end_transactions).review;
                log_transition(
                    id,
                    lifetime,
                    "add_review",
                    end_transactions.add_review(id, lifetime, review),
                );
            }
            continue;
        };
        // The first claim's, when the return claims a panel once more.
        claims
            .entry((id, lifetime, window))
            .or_insert_with(|| as_found(displays, end_transactions));
        let home = panel_home(displays, id, hosts.windows(), panel.size);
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

/// Leave a panel as the end found it, for review: with the record it had
/// before `claim_panels_in`, and no longer one the end waits for. False when
/// the end doesn't return it, or the display lost it since.
pub(crate) fn release_panel_in<H>(
    displays: &mut Displays<H>,
    end_transactions: &mut EndTransactions,
    claims: &mut PanelClaims,
    (id, lifetime): (DisplayId, u64),
    target: WindowTarget,
) -> bool {
    let window = target.window_id;
    let claimed = claims.remove(&(id, lifetime, window));
    let here = displays
        .get(id)
        .is_some_and(|d| d.lifetime == lifetime && d.handovers().contains(&target));
    let returning = end_transactions
        .get(id, lifetime)
        .and_then(|tx| tx.handovers.get(&window))
        .is_some_and(|h| h.state.is_returning());
    if !(here && returning) {
        return false;
    }
    let before = claimed
        .unwrap_or_else(|| Unclaimed::of(displays, end_transactions, (id, lifetime), target, None));
    displays.restore_record_on_if(id, window, None, before.record);
    log_transition(
        id,
        lifetime,
        "release",
        end_transactions.release(id, lifetime, before.review),
    );
    true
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
    hosted_panel::host_outcome(hosts, |w| tx.handovers.get(&w).map(|h| &h.state))
}

/// Whether `panel` staying is no failure of its own, so the end leaves it as
/// it found it: macOS doesn't say which window is its parent and one that may
/// be stays, or its parent isn't the end's to return. One that was a Handover
/// before the end, by itself or as a further window of its app, is left alike
/// and keeps the home it had.
pub(crate) fn leaves_untouched(panel: &PanelReturn) -> bool {
    panel.panel.attached == Attached::Unknown || panel.hosts.is_none()
}

/// The next of the panels that wait for their hosts.
#[derive(Debug)]
pub(crate) enum NextPanel {
    /// The first whose own hosts settled, by index.
    Ready(usize),
    /// None yet: look again after the next return of the end settles.
    Wait(oneshot::Receiver<()>),
}

pub(crate) fn next_panel_in(
    end_transactions: &EndTransactions,
    waiters: &mut EndWaiters,
    (id, lifetime): (DisplayId, u64),
    waiting: &[&PanelReturn],
) -> NextPanel {
    let settled = |panel: &&PanelReturn| {
        host_outcome_in(end_transactions, (id, lifetime), panel) != HostOutcome::Pending
    };
    if let Some(ready) = waiting.iter().position(settled) {
        return NextPanel::Ready(ready);
    }
    let (tx, rx) = oneshot::channel();
    waiters.entry((id, lifetime)).or_default().push(tx);
    NextPanel::Wait(rx)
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
        let end_transactions = &self.end_transactions;
        self.panel_claims
            .retain(|&(d, lt, _), _| end_transactions.is_returning(d, lt));
        let attempted = &self.attempted_end_handovers;
        let ordered = claim_panels_in(
            &mut self.displays,
            &mut self.end_transactions,
            &mut self.panel_claims,
            (id, lifetime),
            targets,
            &panels,
            |w| attempted.contains(&(id, lifetime, w)),
        );
        for PanelReturn { panel, hosts } in &panels {
            tracing::info!(
                "display {id}: Open or Save panel {} has {} returning host(s), attached to {:?}",
                panel.target.window_id,
                hosts.as_ref().map_or(0, |h| h.windows().len()),
                panel.attached
            );
        }
        (ordered, panels)
    }

    /// A window that may be the panel's parent stayed on ended display `id`,
    /// and so does the panel, as the end found it.
    fn release_panel(&mut self, ctx: &ReturnCtx, target: WindowTarget) {
        let (id, lifetime, window) = (ctx.id, ctx.lifetime, target.window_id);
        if release_panel_in(
            &mut self.displays,
            &mut self.end_transactions,
            &mut self.panel_claims,
            (id, lifetime),
            target,
        ) {
            self.attempted_end_handovers.insert((id, lifetime, window));
            self.wake_if_end_transaction_settled(id, lifetime);
            tracing::info!("display {id}: panel {window} stays with a window that may be its own");
        } else {
            self.reconcile_ineligible_end_handover(id, lifetime, window);
        }
    }

    /// None of `targets` can move any more, for `reason`: a panel whose
    /// possible parent stays with it is no failure of its own.
    pub(super) fn fail_rest(&mut self, ctx: &ReturnCtx, targets: &[WindowTarget], reason: &str) {
        let end = (ctx.id, ctx.lifetime);
        let (untouched, failed): (Vec<WindowTarget>, Vec<WindowTarget>) =
            targets.iter().partition(|t| {
                ctx.panel(**t).is_some_and(|p| {
                    leaves_untouched(p)
                        && host_outcome_in(&self.end_transactions, end, p) != HostOutcome::Left
                })
            });
        for target in untouched {
            self.release_panel(ctx, target);
        }
        self.fail_end_handovers(ctx.id, ctx.lifetime, &failed, reason);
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

/// Return each of the panels `waiting`, of one app, once its own hosts
/// settled. Gives those left when no window can move any more.
pub(super) async fn return_waiting(
    this: &WeakEntity<Core>,
    core: &Entity<Core>,
    ctx: &ReturnCtx,
    mut waiting: Vec<WindowTarget>,
    cx: &mut AsyncApp,
) -> Vec<WindowTarget> {
    let end = (ctx.id, ctx.lifetime);
    waiting.retain(|t| ctx.panel(*t).is_some());
    while !waiting.is_empty() {
        let panels: Vec<&PanelReturn> = waiting.iter().filter_map(|t| ctx.panel(*t)).collect();
        let Ok(next) = this.update(cx, |core, _| {
            next_panel_in(
                &core.end_transactions,
                &mut core.end_host_waiters,
                end,
                &panels,
            )
        }) else {
            return waiting;
        };
        match next {
            NextPanel::Wait(settled) => {
                settled.await.ok();
            }
            NextPanel::Ready(i) => match run_one_return(this, core, ctx, panels[i], cx).await {
                TargetStep::Done | TargetStep::Stayed => {
                    waiting.remove(i);
                }
                TargetStep::HostMoves => {}
                TargetStep::RunnerUnavailable => return waiting,
            },
        }
    }
    waiting
}

/// Return `panel` after its app's own windows. An app that stayed keeps its
/// panel beside it, and so does each window that may be the parent of a
/// panel macOS names none for. A panel that stays alone, or that macOS stops
/// placing, leaves the user an app that takes no input: the Viewer opens on
/// it.
pub(super) async fn run_one_return(
    this: &WeakEntity<Core>,
    core: &Entity<Core>,
    ctx: &ReturnCtx,
    returning: &PanelReturn,
    cx: &mut AsyncApp,
) -> TargetStep {
    let (id, lifetime, target) = (ctx.id, ctx.lifetime, returning.panel.target);
    let untouched = leaves_untouched(returning);
    let Ok(hosts) = this.update(cx, |core, _| {
        let hosts = host_outcome_in(&core.end_transactions, (id, lifetime), returning);
        if hosts == HostOutcome::Stayed && !untouched {
            core.panel_stayed(ctx, target.window_id, super::STAYED.into());
        }
        hosts
    }) else {
        return TargetStep::Done;
    };
    match hosts {
        HostOutcome::Left => {}
        HostOutcome::Pending => return TargetStep::HostMoves,
        HostOutcome::Stayed if !untouched => return TargetStep::Stayed,
        HostOutcome::Stayed => {}
    }
    let of = returning.hosts.clone();
    let (hosts, departure) = cx
        .background_executor()
        .spawn(async move {
            let hosts = of.map_or(hosts, |of| {
                hosted_panel::confirmed(&of, hosts, |w| windows::any_still_shows(id, w))
            });
            (hosts, windows::departure(id, target))
        })
        .await;
    if hosts == HostOutcome::Stayed && departure != Departure::Left {
        this.update(cx, |core, _| core.release_panel(ctx, target))
            .ok();
        return TargetStep::Stayed;
    }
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
