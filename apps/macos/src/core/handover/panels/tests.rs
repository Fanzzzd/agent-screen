use super::*;
use crate::core::handover::plan::{AfterLook, ReturnPlan, after_look, plan_returns};
use crate::core::handover::transaction::{EndSeed, build_end_transaction};
use crate::model::{Owner, Rect};
use agent_screen_model::end_transaction::EndDisplayState;
use agent_screen_model::hosted_panel::Sheet;
use agent_screen_model::window_turn::Turn;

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
        attached: parent.map_or(Attached::Alone, |t| Attached::To(t.window_id)),
        beside: vec![DOCUMENT.window_id, DRAFT.window_id],
    }
}

fn returning(hosts: &[WindowTarget]) -> PanelReturn {
    PanelReturn {
        panel: panel(None),
        hosts: Some(Hosts::Any(hosts.to_vec())),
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
    ended_with(reason, &[DOCUMENT, NOTES])
}

fn ended_with(
    reason: EndReason,
    handovers: &[WindowTarget],
) -> (Displays<()>, EndTransactions, u64) {
    let mut displays = Displays::<()>::default();
    let owner = Owner {
        session_key: "s1".into(),
        client: "Claude".into(),
        title: "Work".into(),
        connection: 1,
    };
    displays.add(7, "Agent 1".into(), (1280.0, 800.0), Some(owner), ());
    for &window in handovers {
        displays.claim_on(7, window, Origin::HandedOver, Some(host_home()));
    }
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
    let panels = with_hosts(displays, transactions, (7, lifetime), vec![panel(None)]);
    claim_panels_in(
        displays,
        transactions,
        &mut PanelClaims::default(),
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
            let panels = with_hosts(&displays, &transactions, (7, lt), vec![panel(Some(parent))]);
            let order = claim_panels_in(
                &mut displays,
                &mut transactions,
                &mut PanelClaims::default(),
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
        assert_eq!(panels[0].hosts, Some(Hosts::Any(vec![DOCUMENT])));
        assert!(waits_on_panel(DOCUMENT, &panels));
    }

    // A panel recorded as a Handover fails with its window.
    let (displays, transactions, lt) = ended(EndReason::Finished);
    let panels = with_hosts(&displays, &transactions, (7, lt), vec![panel(Some(DRAFT))]);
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

            let panels = with_hosts(
                &displays,
                &transactions,
                (7, lt),
                vec![panel(Some(DOCUMENT))],
            );
            let mut claim = || {
                claim_panels_in(
                    &mut displays,
                    &mut transactions,
                    &mut PanelClaims::default(),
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
    let (displays, mut transactions, lt) = ended(EndReason::Finished);
    let hosts = |t: &EndTransactions| {
        with_hosts(&displays, t, (7, lt), vec![panel(Some(DOCUMENT))])[0]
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
    assert_eq!(hosts(&transactions), Some(Hosts::Any(vec![DOCUMENT])));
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

/// A panel macOS names no parent for, in an app that shows only `DOCUMENT`.
fn unknown() -> HostedPanel {
    HostedPanel {
        attached: Attached::Unknown,
        beside: vec![DOCUMENT.window_id],
        ..panel(None)
    }
}

#[test]
fn a_panel_that_may_belong_to_a_recorded_window_stays() {
    for reason in [EndReason::Finished, EndReason::Disconnected] {
        let (mut displays, transactions, lt) = ended(reason);
        let hosts = |displays: &Displays<()>| {
            with_hosts(displays, &transactions, (7, lt), vec![unknown()])[0]
                .hosts
                .clone()
        };
        assert_eq!(hosts(&displays), Some(Hosts::Every(vec![DOCUMENT])));
        // The agent's draft is minimized: only its record tells.
        displays.claim_on(7, DRAFT, Origin::Launched, None);
        assert_eq!(hosts(&displays), None);
    }
}

/// One end of display 7, driven as `Core` drives it.
struct End {
    displays: Displays<()>,
    transactions: EndTransactions,
    claims: PanelClaims,
    lt: u64,
}

impl End {
    fn new(reason: EndReason, handovers: &[WindowTarget]) -> Self {
        let (displays, transactions, lt) = ended_with(reason, handovers);
        Self {
            displays,
            transactions,
            claims: PanelClaims::default(),
            lt,
        }
    }

    fn look(&mut self, targets: &[WindowTarget], found: &[HostedPanel]) -> AfterLook {
        after_look(
            &mut self.displays,
            &mut self.transactions,
            &mut self.claims,
            (7, self.lt),
            targets,
            found,
            |_| false,
        )
    }

    fn plan(&self, moving: &[WindowId], in_flight: &[WindowId]) -> ReturnPlan {
        plan_returns(
            &self.displays,
            &self.transactions,
            (7, self.lt),
            moving,
            |w| in_flight.contains(&w),
            |_| false,
        )
    }

    fn claim(&mut self, targets: &[WindowTarget], panel: &HostedPanel) -> PanelReturn {
        let found = vec![panel.clone()];
        let panels = with_hosts(&self.displays, &self.transactions, (7, self.lt), found);
        claim_panels_in(
            &mut self.displays,
            &mut self.transactions,
            &mut self.claims,
            (7, self.lt),
            targets,
            &panels,
            |_| false,
        );
        panels.into_iter().next().unwrap()
    }

    fn settle(&mut self, window: WindowTarget, left: bool) {
        let w = window.window_id;
        let settled = if left {
            self.transactions.confirm_returned(7, self.lt, w)
        } else {
            let stayed = crate::core::handover::STAYED;
            self.transactions.fail(7, self.lt, w, stayed)
        };
        settled.unwrap();
    }

    fn outcome(&self, panel: &PanelReturn) -> HostOutcome {
        host_outcome_in(&self.transactions, (7, self.lt), panel)
    }

    fn untouched(&self, panel: &PanelReturn) -> bool {
        leaves_untouched(&self.claims, (7, self.lt), &panel.panel)
    }

    fn release(&mut self) -> bool {
        release_panel_in(
            &mut self.displays,
            &mut self.transactions,
            &mut self.claims,
            (7, self.lt),
            PANEL,
        )
    }

    fn turn_takes(&mut self, window: WindowTarget) {
        let WindowTarget { pid, window_id } = window;
        let turns = &mut self.displays.turns;
        turns.set_turn(7, window_id, pid, "App", Turn::Use);
        turns.start_moving_to(window_id, 9).unwrap();
    }

    fn panel_record(&self) -> Option<&Record> {
        self.displays.get(7).unwrap().records.get(&PANEL.window_id)
    }

    fn panel_state(&self) -> Option<HandoverReturnState> {
        state(&self.transactions, self.lt, PANEL.window_id)
    }

    fn in_review(&self) -> Vec<WindowId> {
        let tx = self.transactions.get(7, self.lt).unwrap();
        tx.review_windows.iter().map(|r| r.window_id).collect()
    }
}

const REASONS: [EndReason; 2] = [EndReason::Finished, EndReason::Disconnected];

#[test]
fn a_look_that_finds_every_window_in_place_claims_nothing_yet() {
    let mut end = End::new(EndReason::Finished, &[DOCUMENT, NOTES]);
    let look = end.look(&[DOCUMENT, NOTES], &[panel(Some(DOCUMENT))]);
    assert_eq!(look, AfterLook::Unchanged);
    assert_eq!(end.panel_state(), None);
}

#[test]
fn a_panel_outlives_a_take_back_that_ends_during_the_transit_check() {
    for (reason, found) in REASONS
        .into_iter()
        .flat_map(|r| [(r, panel(Some(DOCUMENT))), (r, unknown())])
    {
        for turn in [false, true] {
            // The look finds the panel; the user's Take Back starts and ends,
            // and a Window Turn may take the other app's window.
            let mut end = End::new(reason, &[DOCUMENT, NOTES]);
            end.displays.give_back(7, DOCUMENT).unwrap();
            let targets = if turn {
                end.turn_takes(NOTES);
                let targets = [DOCUMENT, NOTES];
                let look = end.look(&targets, std::slice::from_ref(&found));
                assert_eq!(look, AfterLook::Replan(vec![NOTES.window_id]));
                let plan = end.plan(&[NOTES.window_id], &[]);
                assert_eq!(
                    plan,
                    ReturnPlan {
                        deferred: vec![NOTES.window_id],
                        taken_back: Vec::new(),
                        targets: vec![PANEL],
                        missing: vec![DOCUMENT.window_id],
                    }
                );
                plan.targets
            } else {
                end.displays.give_back(7, NOTES).unwrap();
                end.settle(NOTES, true);
                let look = end.look(&[DOCUMENT], std::slice::from_ref(&found));
                assert_eq!(look, AfterLook::PanelsOnly(vec![PANEL]));
                vec![PANEL]
            };
            end.settle(DOCUMENT, true);
            assert!(end.transactions.is_returning(7, end.lt));

            // The return claims it once more, though it left the list since.
            let again = with_found(Vec::new(), vec![found.clone()]);
            assert_eq!(again, std::slice::from_ref(&found));
            assert_eq!(with_found(again.clone(), again.clone()), again);
            let claimed = end.claim(&targets, &found);
            assert_eq!(claimed.hosts.as_ref().unwrap().windows(), [DOCUMENT]);
            assert_eq!(end.outcome(&claimed), HostOutcome::Left);
            assert!(end.panel_state().unwrap().is_returning());
        }
    }
}

#[test]
fn a_take_back_still_under_way_is_not_missing() {
    let mut end = End::new(EndReason::Finished, &[DOCUMENT, NOTES]);
    end.displays.give_back(7, DOCUMENT).unwrap();
    let in_flight = [DOCUMENT.window_id];
    let plan = end.plan(&[], &in_flight);
    assert_eq!(plan.targets, [NOTES]);
    assert!(plan.missing.is_empty());
    let plan = end.plan(&[], &[NOTES.window_id]);
    assert_eq!(plan.taken_back, [NOTES.window_id]);
    assert_eq!(plan.missing, in_flight);
}

#[test]
fn a_panel_stays_with_a_window_a_turn_takes_during_the_transit_check() {
    for reason in REASONS {
        // Its own window goes, or one that may be.
        for (found, taken_back) in [
            (panel(Some(DRAFT)), None),
            (unknown(), None),
            (unknown(), Some(DOCUMENT)),
        ] {
            let mut end = End::new(reason, &[DOCUMENT, DRAFT]);
            if let Some(window) = taken_back {
                end.displays.give_back(7, window).unwrap();
            }
            end.turn_takes(DRAFT);
            let look = end.look(&[DOCUMENT, DRAFT], std::slice::from_ref(&found));
            assert_eq!(look, AfterLook::Replan(vec![DRAFT.window_id]));
            let plan = end.plan(&[DRAFT.window_id], &[]);
            let still_here = taken_back.is_none().then_some(DOCUMENT);
            assert_eq!(plan.targets, Vec::from_iter(still_here));
            assert_eq!(end.panel_state(), None);
            assert_eq!(end.panel_record(), None);
            assert_eq!(end.in_review(), [PANEL.window_id]);
        }
    }
}

#[test]
fn a_panel_moves_only_once_every_possible_parent_left() {
    let both = [DOCUMENT, DRAFT];
    for reason in REASONS {
        for (first, last, leaves) in [
            (DOCUMENT, DRAFT, true),
            (DOCUMENT, DRAFT, false),
            (DRAFT, DOCUMENT, false),
        ] {
            let mut end = End::new(reason, &both);
            let claimed = end.claim(&both, &unknown());
            assert_eq!(claimed.hosts, Some(Hosts::Every(both.to_vec())));
            end.settle(first, true);
            assert_eq!(end.outcome(&claimed), HostOutcome::Pending);
            let mut waiters = EndWaiters::default();
            let key = (7, end.lt);
            assert!(host_waiter_in(&end.transactions, &mut waiters, key, &claimed).is_some());
            end.settle(last, leaves);
            assert!(end.transactions.is_returning(7, end.lt));
            if leaves {
                assert_eq!(end.outcome(&claimed), HostOutcome::Left);
                continue;
            }

            // The panel is as the end found it, and no failure of its own.
            assert_eq!(end.outcome(&claimed), HostOutcome::Stayed);
            assert!(end.untouched(&claimed));
            assert!(end.release());
            assert_eq!(end.panel_record(), None);
            assert_eq!(end.panel_state(), None);
            assert_eq!(end.in_review(), [PANEL.window_id]);
            let tx = end.transactions.get(7, end.lt).unwrap();
            assert_eq!(tx.state(), EndDisplayState::Failed);
            assert_eq!(tx.failed_handovers().len(), 1);
            assert!(!end.release());

            // Nor does a later look take it.
            let later = end.claim(&[], &unknown());
            assert_eq!(later.hosts, None);
            assert_eq!(end.panel_state(), None);
        }
    }
}

#[test]
fn one_possible_parent_that_stays_decides_at_once() {
    let both = [DOCUMENT, DRAFT];
    for reason in REASONS {
        let mut end = End::new(reason, &both);
        let of_unknown = end.claim(&both, &unknown());
        let alone = PanelReturn {
            panel: panel(None),
            hosts: Some(Hosts::Any(both.to_vec())),
        };
        let sheet = PanelReturn {
            panel: panel(Some(DRAFT)),
            hosts: Some(Hosts::Any(vec![DRAFT])),
        };
        end.settle(DOCUMENT, false);
        assert_eq!(end.outcome(&of_unknown), HostOutcome::Stayed);
        assert_eq!(end.outcome(&alone), HostOutcome::Pending);
        end.settle(DRAFT, true);
        assert_eq!(end.outcome(&of_unknown), HostOutcome::Stayed);
        // A panel that stops its whole app, or whose own window left, goes.
        assert_eq!(end.outcome(&alone), HostOutcome::Left);
        assert_eq!(end.outcome(&sheet), HostOutcome::Left);
        assert!(!end.untouched(&alone));
        assert!(!end.untouched(&sheet));
    }
}

#[test]
fn a_released_panel_keeps_the_agents_record() {
    let mut end = End::new(EndReason::Finished, &[DOCUMENT]);
    end.displays.claim_on(7, PANEL, Origin::Launched, None);
    let before = end.panel_record().cloned();
    end.claim(&[DOCUMENT], &unknown());
    // Claimed once more, as the return does after the look.
    end.claim(&[DOCUMENT, PANEL], &unknown());
    assert_ne!(end.panel_record().cloned(), before);
    end.settle(DOCUMENT, false);
    assert!(end.release());
    assert_eq!(end.panel_record().cloned(), before);

    // The user took the panel back meanwhile: nothing to put back.
    let mut end = End::new(EndReason::Finished, &[DOCUMENT]);
    end.claim(&[DOCUMENT], &unknown());
    end.displays.give_back(7, PANEL).unwrap();
    assert!(!end.release());
    assert_eq!(end.panel_record(), None);

    // One the user handed over is the end's to answer for.
    let mut end = End::new(EndReason::Finished, &[DOCUMENT, PANEL]);
    let claimed = end.claim(&[DOCUMENT, PANEL], &unknown());
    assert!(!end.untouched(&claimed));
}

#[test]
fn a_sheet_on_each_of_two_documents_names_no_parent_for_either() {
    let frame = Rect::new(2000.0, 100.0, 800.0, 450.0);
    let sheet = |on: WindowTarget, window, frame| Sheet {
        on: on.window_id,
        window,
        frame: Some(frame),
    };
    for reason in REASONS {
        // The user's document goes home, the agent's draft is for review.
        let claimed_of = |sheets: &[Sheet]| {
            let mut end = End::new(reason, &[DOCUMENT, NOTES]);
            end.displays.claim_on(7, DRAFT, Origin::Launched, None);
            let beside = vec![DOCUMENT.window_id, DRAFT.window_id];
            let found = HostedPanel {
                attached: hosted_panel::attached((PANEL.window_id, frame), None, &beside, sheets),
                beside,
                ..panel(None)
            };
            end.claim(&[DOCUMENT, NOTES], &found);
            (end.panel_state().is_some(), end.in_review().is_empty())
        };
        let away = frame.offset(300.0, 0.0);
        let unclear = [sheet(DOCUMENT, None, frame), sheet(DRAFT, None, frame)];
        assert_eq!(claimed_of(&unclear), (false, false));
        let neither = [sheet(DOCUMENT, None, away), sheet(DRAFT, None, away)];
        assert_eq!(claimed_of(&neither), (false, false));
        let id = Some(PANEL.window_id);
        let by_window = [sheet(DOCUMENT, id, away), sheet(DRAFT, None, frame)];
        assert_eq!(claimed_of(&by_window), (true, true));
        let by_frame = [sheet(DOCUMENT, None, away), sheet(DRAFT, None, frame)];
        assert_eq!(claimed_of(&by_frame), (false, false));
        let by_frame = [sheet(DOCUMENT, None, frame), sheet(DRAFT, None, away)];
        assert_eq!(claimed_of(&by_frame), (true, true));
    }
}
