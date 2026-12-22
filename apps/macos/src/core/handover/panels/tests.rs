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
    let panels = with_hosts(displays, transactions, (7, lifetime), vec![panel(None)]);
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
            let panels = with_hosts(&displays, &transactions, (7, lt), vec![panel(Some(parent))]);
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

/// A panel macOS names no parent for, in an app that shows only `DOCUMENT`.
fn unknown() -> HostedPanel {
    HostedPanel {
        attached: None,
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
        assert_eq!(hosts(&displays), Some(vec![DOCUMENT]));
        // The agent's draft is minimized: only its record tells.
        displays.claim_on(7, DRAFT, Origin::Launched, None);
        assert_eq!(hosts(&displays), None);
    }
}

#[test]
fn a_panel_outlives_a_take_back_that_ends_during_the_transit_check() {
    for reason in [EndReason::Finished, EndReason::Disconnected] {
        let (mut displays, mut transactions, lt) = ended(reason);
        transactions
            .confirm_returned(7, lt, NOTES.window_id)
            .unwrap();
        // The look finds the panel; the user's Take Back starts and ends.
        let found = vec![panel(Some(DOCUMENT))];
        displays.give_back(7, DOCUMENT).unwrap();
        assert!(taken_back_in(&transactions, (7, lt), &[], &[]).is_empty());

        let panels = with_hosts(&displays, &transactions, (7, lt), found.clone());
        let order = claim_panels_in(
            &mut displays,
            &mut transactions,
            (7, lt),
            &[DOCUMENT],
            &panels,
            |_| false,
        );
        assert_eq!(order, [DOCUMENT, PANEL]);
        transactions
            .confirm_returned(7, lt, DOCUMENT.window_id)
            .unwrap();
        assert!(transactions.is_returning(7, lt));

        // The return claims it once more, though it left the list meanwhile.
        let again = with_found(Vec::new(), found.clone());
        assert_eq!(again, found);
        assert_eq!(with_found(found.clone(), found.clone()), found);
        let panels = with_hosts(&displays, &transactions, (7, lt), again);
        assert_eq!(panels[0].hosts, Some(vec![DOCUMENT]));
        assert_eq!(
            host_outcome_in(&transactions, (7, lt), &panels[0]),
            HostOutcome::Left
        );
        let order = claim_panels_in(
            &mut displays,
            &mut transactions,
            (7, lt),
            &[PANEL],
            &panels,
            |_| false,
        );
        assert_eq!(order, [PANEL]);
        assert!(
            state(&transactions, lt, PANEL.window_id)
                .unwrap()
                .is_returning()
        );
    }
}
