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

/// The panels on display `id` of the apps `targets` belong to.
pub(super) async fn probe(
    id: DisplayId,
    targets: &[WindowTarget],
    cx: &AsyncApp,
) -> Vec<HostedPanel> {
    let pids = pids(targets);
    cx.background_executor()
        .spawn(async move { windows::hosted_panels_on(id, &pids) })
        .await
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
/// Window Turn may take elsewhere hosts none.
pub(crate) fn with_hosts(
    end_transactions: &EndTransactions,
    (id, lifetime): (DisplayId, u64),
    panels: Vec<HostedPanel>,
) -> Vec<PanelReturn> {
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
        .collect();
    let targets: Vec<WindowTarget> = panels.iter().map(|p| p.target).collect();
    panels
        .into_iter()
        .map(|panel| {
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
        let panels = with_hosts(&self.end_transactions, (id, lifetime), panels);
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
mod tests {
    use super::*;
    use crate::core::handover::transaction::{EndSeed, build_end_transaction};
    use crate::model::{Owner, Rect};
    use agent_screen_model::end_transaction::{EndDisplayState, ReviewWindow};

    const PREVIEW: i32 = 50;
    const DOCUMENT: WindowTarget = WindowTarget {
        pid: PREVIEW,
        window_id: 100,
    };
    const PANEL: WindowTarget = WindowTarget {
        pid: PREVIEW,
        window_id: 101,
    };
    const NOTES: WindowTarget = WindowTarget {
        pid: 60,
        window_id: 200,
    };

    /// A document of Preview's that the agent opened.
    const DRAFT: WindowTarget = WindowTarget {
        pid: PREVIEW,
        window_id: 102,
    };

    /// Preview's panel as a sheet of `parent`, or on its own.
    fn panel(parent: Option<WindowTarget>) -> HostedPanel {
        HostedPanel {
            target: PANEL,
            app: "Preview".into(),
            size: (800.0, 450.0),
            attached: Some(parent.iter().map(|t| t.window_id).collect()),
            beside: vec![DOCUMENT.window_id, DRAFT.window_id],
        }
    }

    fn returning(hosts: &[WindowTarget]) -> PanelReturn {
        PanelReturn {
            panel: panel(None),
            hosts: Some(hosts.to_vec()),
        }
    }

    fn host_home() -> Home {
        Home {
            display: None,
            frame: Rect::new(100.0, 200.0, 1000.0, 600.0),
            workspace: Some("2".into()),
            minimized: false,
            space: None,
        }
    }

    /// Display 7 with two handed-over windows, and Preview's panel as
    /// `end_display` finds it: unrecorded, for review.
    fn ended(reason: EndReason) -> (Displays<()>, EndTransactions, u64) {
        let mut displays = Displays::<()>::default();
        let owner = Owner {
            session_key: "s1".into(),
            client: "Claude".into(),
            title: "Work".into(),
            connection: 1,
        };
        displays.add(7, "Agent 1".into(), (1280.0, 800.0), Some(owner), ());
        displays.claim_on(7, DOCUMENT, Origin::HandedOver, Some(host_home()));
        displays.claim_on(7, NOTES, Origin::HandedOver, Some(host_home()));
        assert!(displays.end(7, reason));
        let lifetime = displays.get(7).unwrap().lifetime;
        let seed = EndSeed {
            review_windows: vec![ReviewWindow {
                window_id: PANEL.window_id,
                app: Some("Preview".into()),
                origin: "unknown".into(),
                disposition: None,
                off_screen: None,
            }],
            ..EndSeed::default()
        };
        let (tx, _) = build_end_transaction(&displays, 7, &[], &[], Some(seed)).unwrap();
        let mut transactions = EndTransactions::new();
        assert!(transactions.begin(tx));
        (displays, transactions, lifetime)
    }

    fn claim(
        displays: &mut Displays<()>,
        transactions: &mut EndTransactions,
        lifetime: u64,
        attempted: bool,
    ) -> Vec<WindowTarget> {
        let panels = with_hosts(transactions, (7, lifetime), vec![panel(None)]);
        claim_panels_in(
            displays,
            transactions,
            (7, lifetime),
            &[DOCUMENT, NOTES],
            &panels,
            |_| attempted,
        )
    }

    fn state(
        transactions: &EndTransactions,
        lifetime: u64,
        window: WindowId,
    ) -> Option<HandoverReturnState> {
        let tx = transactions.get(7, lifetime)?;
        tx.handovers.get(&window).map(|h| h.state.clone())
    }

    #[test]
    fn a_panel_becomes_a_handover_the_end_waits_for() {
        // `end_display` and a closed connection return it alike.
        for reason in [EndReason::Finished, EndReason::Disconnected] {
            let (mut displays, mut transactions, lt) = ended(reason);
            assert_eq!(
                claim(&mut displays, &mut transactions, lt, false),
                vec![DOCUMENT, PANEL, NOTES]
            );
            let record = &displays.get(7).unwrap().records[&PANEL.window_id];
            assert_eq!(record.origin, Origin::HandedOver);
            assert_eq!(
                record.home,
                Some(hosted_panel::home(&host_home(), (800.0, 450.0)))
            );
            transactions
                .confirm_returned(7, lt, DOCUMENT.window_id)
                .unwrap();
            transactions
                .confirm_returned(7, lt, NOTES.window_id)
                .unwrap();
            let tx = transactions.get(7, lt).unwrap();
            assert_eq!(tx.state(), EndDisplayState::Returning);
            assert!(tx.review_windows.is_empty());
            assert_eq!(
                tx.handovers[&PANEL.window_id].app.as_deref(),
                Some("Preview")
            );
        }
    }

    #[test]
    fn a_panel_the_agent_marked_goes_home_too() {
        let (mut displays, mut transactions, lt) = ended(EndReason::Finished);
        displays.claim_on(7, PANEL, Origin::Launched, None);
        claim(&mut displays, &mut transactions, lt, false);
        let record = &displays.get(7).unwrap().records[&PANEL.window_id];
        assert_eq!(record.origin, Origin::HandedOver);
        assert!(record.home.is_some());

        // One adopted as a Handover gets the home it lacks.
        let (mut displays, mut transactions, lt) = ended(EndReason::Finished);
        displays.claim_on(7, PANEL, Origin::HandedOver, None);
        claim(&mut displays, &mut transactions, lt, false);
        assert!(
            displays.get(7).unwrap().records[&PANEL.window_id]
                .home
                .is_some()
        );
    }

    #[test]
    fn a_panel_that_is_not_the_ends_to_move_is_left() {
        let tracked = |transactions: &EndTransactions, lt| {
            transactions
                .get(7, lt)
                .unwrap()
                .handovers
                .contains_key(&PANEL.window_id)
        };
        let as_before = vec![DOCUMENT, NOTES];
        let (mut displays, mut transactions, lt) = ended(EndReason::Finished);
        assert_eq!(claim(&mut displays, &mut transactions, lt, true), as_before);
        // Another end of a display with this id.
        assert_eq!(
            claim(&mut displays, &mut transactions, lt + 1, false),
            as_before
        );
        // The user has it already.
        displays.give_back(7, PANEL);
        assert_eq!(
            claim(&mut displays, &mut transactions, lt, false),
            as_before
        );
        assert!(!tracked(&transactions, lt));

        let (mut displays, mut transactions, lt) = ended(EndReason::ClosedByUser);
        assert_eq!(
            claim(&mut displays, &mut transactions, lt, false),
            as_before
        );
        assert!(!tracked(&transactions, lt));
    }

    #[test]
    fn a_sheet_of_a_window_for_review_stays_with_it() {
        for reason in [EndReason::Finished, EndReason::Disconnected] {
            let (mut displays, mut transactions, lt) = ended(reason);
            displays.claim_on(7, DRAFT, Origin::Launched, None);
            let targets = [DOCUMENT, NOTES];
            let mut claim_sheet_of = |parent| {
                let panels = with_hosts(&transactions, (7, lt), vec![panel(Some(parent))]);
                let order = claim_panels_in(
                    &mut displays,
                    &mut transactions,
                    (7, lt),
                    &targets,
                    &panels,
                    |_| false,
                );
                (order, panels)
            };
            let (order, panels) = claim_sheet_of(DRAFT);
            assert_eq!(order, targets);
            assert_eq!(panels[0].hosts, None);
            assert!(!waits_on_panel(DOCUMENT, &panels));
            let (order, panels) = claim_sheet_of(DOCUMENT);
            assert_eq!(order, [DOCUMENT, PANEL, NOTES]);
            assert_eq!(panels[0].hosts, Some(vec![DOCUMENT]));
            assert!(waits_on_panel(DOCUMENT, &panels));
        }

        // A panel recorded as a Handover fails with its window.
        let (_, transactions, lt) = ended(EndReason::Finished);
        let panels = with_hosts(&transactions, (7, lt), vec![panel(Some(DRAFT))]);
        assert_eq!(
            host_outcome_in(&transactions, (7, lt), &panels[0]),
            HostOutcome::Stayed
        );
    }

    #[test]
    fn a_panel_waits_for_its_apps_return() {
        let (mut displays, mut transactions, lt) = ended(EndReason::Finished);
        claim(&mut displays, &mut transactions, lt, false);
        let one = returning(&[DOCUMENT]);
        let mut waiters = EndWaiters::default();
        let outcome = |t: &EndTransactions| host_outcome_in(t, (7, lt), &one);
        // Another app's window says nothing about Preview's.
        transactions
            .confirm_returned(7, lt, NOTES.window_id)
            .unwrap();
        assert_eq!(outcome(&transactions), HostOutcome::Pending);
        let mut settled = host_waiter_in(&transactions, &mut waiters, (7, lt), &one).unwrap();
        wake_hosts_in(&mut waiters, 7, lt + 1);
        assert_eq!(settled.try_recv(), Ok(None));
        wake_hosts_in(&mut waiters, 7, lt);
        assert_eq!(settled.try_recv(), Ok(Some(())));

        let mut stayed = transactions.clone();
        stayed
            .fail(7, lt, DOCUMENT.window_id, crate::core::handover::STAYED)
            .unwrap();
        assert_eq!(outcome(&stayed), HostOutcome::Stayed);
        transactions
            .confirm_returned(7, lt, DOCUMENT.window_id)
            .unwrap();
        assert_eq!(outcome(&transactions), HostOutcome::Left);
        for settled in [&stayed, &transactions] {
            assert!(host_waiter_in(settled, &mut waiters, (7, lt), &one).is_none());
        }
        assert_eq!(
            host_outcome_in(&transactions, (7, lt + 1), &one),
            HostOutcome::Stayed
        );
    }

    #[test]
    fn a_host_the_user_takes_back_still_brings_its_panel() {
        for reason in [EndReason::Finished, EndReason::Disconnected] {
            for back in [true, false] {
                let mut displays = Displays::<()>::default();
                displays.add(7, "Agent 1".into(), (1280.0, 800.0), None, ());
                displays.claim_on(7, DOCUMENT, Origin::HandedOver, Some(host_home()));
                // The user takes back the only window as the display ends.
                let given = displays.give_back(7, DOCUMENT).unwrap();
                assert!(displays.end(7, reason));
                let lt = displays.get(7).unwrap().lifetime;
                let moving = [DOCUMENT.window_id];
                let (tx, _) = build_end_transaction(&displays, 7, &[], &moving, None).unwrap();
                let mut transactions = EndTransactions::new();
                assert!(transactions.begin(tx));
                assert!(displays.handovers_at_end(7).is_empty());

                let hosts = taken_back_in(&transactions, (7, lt), &moving, &[]);
                assert_eq!(hosts, [DOCUMENT]);
                assert!(taken_back_in(&transactions, (7, lt), &moving, &hosts).is_empty());
                assert!(taken_back_in(&transactions, (7, lt), &[], &[]).is_empty());

                let panels = with_hosts(&transactions, (7, lt), vec![panel(Some(DOCUMENT))]);
                let mut claim = || {
                    claim_panels_in(
                        &mut displays,
                        &mut transactions,
                        (7, lt),
                        &[],
                        &panels,
                        |_| false,
                    )
                };
                assert_eq!(claim(), [PANEL]);
                // Only one return moves it.
                assert!(claim().is_empty());
                assert_eq!(
                    displays.get(7).unwrap().records[&PANEL.window_id].home,
                    Some(hosted_panel::home(&host_home(), (800.0, 450.0)))
                );

                let outcome = |t: &EndTransactions| host_outcome_in(t, (7, lt), &panels[0]);
                assert_eq!(outcome(&transactions), HostOutcome::Pending);
                if back {
                    transactions
                        .confirm_returned(7, lt, DOCUMENT.window_id)
                        .unwrap();
                    assert_eq!(outcome(&transactions), HostOutcome::Left);
                } else {
                    displays.give_back_failed_on(7, given);
                    transactions
                        .fail(7, lt, DOCUMENT.window_id, crate::core::handover::STAYED)
                        .unwrap();
                    assert_eq!(outcome(&transactions), HostOutcome::Stayed);
                }
                // The end waits for the panel, whatever its host did.
                assert!(
                    state(&transactions, lt, PANEL.window_id)
                        .unwrap()
                        .is_returning()
                );
                assert!(transactions.is_returning(7, lt));
            }
        }
    }

    #[test]
    fn a_window_a_turn_moves_hosts_no_panel() {
        let (_, mut transactions, lt) = ended(EndReason::Finished);
        let hosts = |t: &EndTransactions| {
            with_hosts(t, (7, lt), vec![panel(Some(DOCUMENT))])[0]
                .hosts
                .clone()
        };
        transactions
            .defer_for_turn(7, lt, DOCUMENT.window_id)
            .unwrap();
        assert_eq!(hosts(&transactions), None);
        transactions
            .begin_returning(7, lt, DOCUMENT.window_id)
            .unwrap();
        assert_eq!(hosts(&transactions), Some(vec![DOCUMENT]));
    }

    #[test]
    fn only_the_app_with_a_panel_skips_transit() {
        let ctx = ReturnCtx {
            id: 7,
            lifetime: 1,
            transit: Some(9),
            from_label: String::new(),
            panels: vec![returning(&[DOCUMENT])],
        };
        assert_eq!(ctx.transit_for(DOCUMENT), None);
        assert_eq!(ctx.transit_for(PANEL), None);
        assert_eq!(ctx.transit_for(NOTES), Some(9));
        assert_eq!(ctx.stayed(DOCUMENT), crate::core::handover::STAYED);
        assert_eq!(ctx.stayed(PANEL), hosted_panel::stayed("Preview"));
    }
}
