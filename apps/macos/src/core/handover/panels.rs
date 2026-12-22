//! Open and Save panels that go home with their app as a display ends
//! (#700, `agent_screen_model::hosted_panel`). The panel has no record of
//! its own, or an agent's one: it becomes a Handover here, so its return
//! and its failure show in the `end_display` result like its app's.

use super::transaction::log_transition;
use super::{Core, ReturnCtx, TargetStep};
use crate::mac::windows;
use crate::model::{DisplayId, Displays, EndReason, Home, Origin, WindowId, WindowTarget};
use agent_screen_model::end_transaction::EndTransactions;
use agent_screen_model::hosted_panel::{self, HostedPanel};
use agent_screen_model::transit::{Dest, ReturnCause, dest};
use gpui::{AsyncApp, Entity, WeakEntity};
use std::time::Duration;

/// How long a panel gets to follow its window off the display before Agent
/// Screen moves it.
const FOLLOW: Duration = Duration::from_millis(500);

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

pub(super) fn waits_on_panel(pid: i32, panels: &[HostedPanel]) -> bool {
    panels.iter().any(|p| p.target.pid == pid)
}

/// Where the panel's app goes: the home of its first window among
/// `targets`, whether that still waits or the user just took it back.
fn panel_home<H>(
    displays: &Displays<H>,
    id: DisplayId,
    targets: &[WindowTarget],
    panel: &HostedPanel,
) -> Option<Home> {
    let d = displays.get(id)?;
    targets
        .iter()
        .filter(|t| t.pid == panel.target.pid && **t != panel.target)
        .find_map(|t| {
            d.records
                .get(&t.window_id)
                .or_else(|| d.returned_records.get(&t.window_id))
                .and_then(|r| r.home.as_ref())
        })
        .map(|host| hosted_panel::home(host, panel.size))
}

/// Make each of `panels` a Handover on ended display `id` whose return the
/// end waits for, and give `targets` with them in the order they return.
/// Left as it is: a panel already `attempted`, taken back or given away, or
/// one another display holds or a Window Turn moves.
pub(crate) fn claim_panels_in<H>(
    displays: &mut Displays<H>,
    end_transactions: &mut EndTransactions,
    (id, lifetime): (DisplayId, u64),
    targets: &[WindowTarget],
    panels: &[HostedPanel],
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
    for panel in panels {
        let window = panel.target.window_id;
        let free = displays
            .get(id)
            .is_some_and(|d| !d.returned.contains(&window) && !d.given.contains(&window))
            && displays.recorded_display_of(window).is_none_or(|d| d == id)
            && !leaving.contains(&window)
            && !attempted(window);
        if !free {
            continue;
        }
        let home = panel_home(displays, id, targets, panel);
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

/// Whether the app of `panel` left ended display `id`, by its own windows'
/// returns so far.
pub(crate) fn host_left_in(
    end_transactions: &EndTransactions,
    (id, lifetime): (DisplayId, u64),
    panel: &HostedPanel,
    panels: &[HostedPanel],
) -> bool {
    end_transactions.get(id, lifetime).is_some_and(|tx| {
        hosted_panel::host_left(
            tx.handovers
                .values()
                .filter(|h| {
                    h.target.pid == panel.target.pid && !panels.iter().any(|p| p.target == h.target)
                })
                .map(|h| &h.state),
        )
    })
}

impl Core {
    pub(super) fn claim_hosted_panels(
        &mut self,
        id: DisplayId,
        lifetime: u64,
        targets: &[WindowTarget],
        panels: &[HostedPanel],
    ) -> Vec<WindowTarget> {
        let attempted = &self.attempted_end_handovers;
        let ordered = claim_panels_in(
            &mut self.displays,
            &mut self.end_transactions,
            (id, lifetime),
            targets,
            panels,
            |w| attempted.contains(&(id, lifetime, w)),
        );
        if !panels.is_empty() {
            tracing::info!(
                "display {id}: {} Open or Save panel(s) go home with their app",
                panels.len()
            );
        }
        ordered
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

    /// Whether one of `targets` returns to the Transit Display, not home.
    pub(super) fn wants_transit(
        &self,
        id: DisplayId,
        targets: &[WindowTarget],
        panels: &[HostedPanel],
    ) -> bool {
        self.displays.transit.enabled
            && targets
                .iter()
                .filter(|t| !waits_on_panel(t.pid, panels))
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

/// Return `panel` after its app's own windows. An app that stayed keeps its
/// panel beside it. A panel that stays alone leaves the user an app that
/// takes no input: the Viewer opens on it.
pub(super) async fn run_one_return(
    this: &WeakEntity<Core>,
    core: &Entity<Core>,
    ctx: &ReturnCtx,
    panel: &HostedPanel,
    cx: &mut AsyncApp,
) -> TargetStep {
    let (id, lifetime, target) = (ctx.id, ctx.lifetime, panel.target);
    let Ok(host_left) = this.update(cx, |core, _| {
        let left = host_left_in(&core.end_transactions, (id, lifetime), panel, &ctx.panels);
        if !left {
            core.attempted_end_handovers
                .insert((id, lifetime, target.window_id));
            core.fail_end_handover(id, lifetime, target.window_id, super::STAYED);
        }
        left
    }) else {
        return TargetStep::Done;
    };
    if !host_left {
        return TargetStep::Stayed;
    }
    let followed = cx
        .background_executor()
        .spawn(async move { windows::left_display(id, target, FOLLOW) })
        .await;
    if followed {
        windows::forget_seen(target.window_id);
        this.update(cx, |core, _| core.panel_followed(id, lifetime, target))
            .ok();
        return TargetStep::Done;
    }
    let step = super::run_one_handover_return(this, core, ctx, target, cx).await;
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

    fn panel() -> HostedPanel {
        HostedPanel {
            target: PANEL,
            app: "Preview".into(),
            size: (800.0, 450.0),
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
        claim_panels_in(
            displays,
            transactions,
            (7, lifetime),
            &[DOCUMENT, NOTES],
            &[panel()],
            |_| attempted,
        )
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
    fn a_panel_leaves_only_after_its_app() {
        let (mut displays, mut transactions, lt) = ended(EndReason::Finished);
        claim(&mut displays, &mut transactions, lt, false);
        let (one, all) = (panel(), [panel()]);
        transactions
            .fail(7, lt, DOCUMENT.window_id, crate::core::handover::STAYED)
            .unwrap();
        transactions
            .confirm_returned(7, lt, NOTES.window_id)
            .unwrap();
        // Notes left; Preview's document didn't.
        assert!(!host_left_in(&transactions, (7, lt), &one, &all));

        let (mut displays, mut transactions, lt) = ended(EndReason::Finished);
        claim(&mut displays, &mut transactions, lt, false);
        transactions
            .confirm_returned(7, lt, DOCUMENT.window_id)
            .unwrap();
        assert!(host_left_in(&transactions, (7, lt), &one, &all));
        assert!(!host_left_in(&transactions, (7, lt + 1), &one, &all));
    }

    #[test]
    fn only_the_app_with_a_panel_skips_transit() {
        let ctx = ReturnCtx {
            id: 7,
            lifetime: 1,
            transit: Some(9),
            from_label: String::new(),
            panels: vec![panel()],
        };
        assert_eq!(ctx.transit_for(DOCUMENT), None);
        assert_eq!(ctx.transit_for(PANEL), None);
        assert_eq!(ctx.transit_for(NOTES), Some(9));
        assert_eq!(ctx.stayed(DOCUMENT), crate::core::handover::STAYED);
        assert_eq!(ctx.stayed(PANEL), hosted_panel::stayed("Preview"));
    }
}
