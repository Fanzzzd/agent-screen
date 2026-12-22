//! Which panels wait, which stay with a window that does, and what an end
//! puts back for one it leaves.

use super::*;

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
        assert!(!leaves_untouched(&alone));
        assert!(!leaves_untouched(&sheet));
    }
}

#[test]
fn a_panel_that_stops_its_app_waits_for_a_take_back() {
    let both = [DOCUMENT, DRAFT];
    for reason in REASONS {
        for back in [true, false] {
            let mut end = End::new(reason, &both);
            let claimed = end.claim(&both, &panel(None));
            assert_eq!(claimed.hosts, Some(Hosts::Any(both.to_vec())));
            end.settle(DOCUMENT, true);
            assert_eq!(end.outcome(&claimed), HostOutcome::Pending);
            end.settle(DRAFT, back);
            assert_eq!(end.outcome(&claimed), HostOutcome::Left);
        }
    }
}

#[test]
fn a_filed_window_that_still_shows_keeps_a_panel_that_may_be_its_own() {
    let both = [DOCUMENT, DRAFT];
    for reason in REASONS {
        let mut end = End::new(reason, &both);
        let claimed = end.claim(&both, &unknown());
        for window in both {
            end.settle(window, true);
        }
        // AeroSpace filed both, and one hasn't moved yet.
        let hosts = claimed.hosts.clone().unwrap();
        let shows = |filed: WindowTarget| {
            hosted_panel::confirmed(&hosts, end.outcome(&claimed), |w| w.contains(&filed))
        };
        assert_eq!(shows(DRAFT), HostOutcome::Stayed);
        assert_eq!(shows(NOTES), HostOutcome::Left);
        assert!(leaves_untouched(&claimed));
        assert!(end.release());
        assert_eq!(end.panel_record(), None);
        assert_eq!(end.in_review(), [PANEL.window_id]);
        let tx = end.transactions.get(7, end.lt).unwrap();
        assert_eq!(tx.state(), EndDisplayState::Review);
    }
}

#[test]
fn a_panel_waits_only_for_its_own_app() {
    const NOTES_PANEL: WindowTarget = WindowTarget {
        pid: NOTES.pid,
        window_id: 201,
    };
    let mut end = End::new(EndReason::Finished, &[DOCUMENT, NOTES]);
    let previews = end.claim(&[DOCUMENT, NOTES], &panel(Some(DOCUMENT)));
    let of_notes = HostedPanel {
        target: NOTES_PANEL,
        attached: Attached::To(NOTES.window_id),
        beside: vec![NOTES.window_id],
        ..panel(None)
    };
    let of_notes = end.claim(&[DOCUMENT, NOTES], &of_notes);
    let waiting = [&previews, &of_notes];
    let mut waiters = EndWaiters::default();
    let key = (7, end.lt);
    let next = |end: &End, waiters: &mut EndWaiters| {
        next_panel_in(&end.transactions, waiters, key, &waiting)
    };
    let NextPanel::Wait(mut settled) = next(&end, &mut waiters) else {
        panic!("both windows still move");
    };
    // Preview's window still moves, and is first.
    end.settle(NOTES, true);
    wake_hosts_in(&mut waiters, 7, end.lt);
    assert_eq!(settled.try_recv(), Ok(Some(())));
    assert!(matches!(next(&end, &mut waiters), NextPanel::Ready(1)));
    end.settle(DOCUMENT, false);
    assert!(matches!(next(&end, &mut waiters), NextPanel::Ready(0)));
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
}

/// Preview's panel as a further window of an app the user handed over: a
/// Handover without a home, before the display ends.
fn adopted(reason: EndReason, handovers: &[WindowTarget], home: Option<Home>) -> End {
    let mut displays = Displays::<()>::default();
    displays.add(7, "Agent 1".into(), (1280.0, 800.0), None, ());
    for &window in handovers {
        displays.claim_on(7, window, Origin::HandedOver, Some(host_home()));
    }
    displays.claim_on(7, PANEL, Origin::HandedOver, home);
    unlisted(displays, reason)
}

/// The end of display 7 whose look listed nothing for review.
fn unlisted(mut displays: Displays<()>, reason: EndReason) -> End {
    assert!(displays.end(7, reason));
    let lt = displays.get(7).unwrap().lifetime;
    let seed = EndSeed {
        handover_apps: std::iter::once((PANEL.window_id, "Preview".into())).collect(),
        ..EndSeed::default()
    };
    let (tx, _) = build_end_transaction(&displays, 7, &[], &[], Some(seed)).unwrap();
    let mut transactions = EndTransactions::new();
    assert!(transactions.begin(tx));
    End {
        displays,
        transactions,
        claims: PanelClaims::default(),
        lt,
    }
}

#[test]
fn a_panel_that_opened_after_the_ends_look_is_for_review_too() {
    for reason in REASONS {
        for (origin, started) in [("unknown", false), ("launched", true)] {
            // A possible parent stays, on its own or as the agent's draft.
            for claimed in [true, false] {
                let mut displays = Displays::<()>::default();
                displays.add(7, "Agent 1".into(), (1280.0, 800.0), None, ());
                displays.claim_on(7, DOCUMENT, Origin::HandedOver, Some(host_home()));
                if !claimed {
                    displays.claim_on(7, DRAFT, Origin::Launched, None);
                }
                if started {
                    displays.get_mut(7).unwrap().started.insert(PREVIEW);
                }
                let mut end = unlisted(displays, reason);
                assert!(end.in_review().is_empty());
                let found = end.claim(&[DOCUMENT], &unknown());
                assert_eq!(found.hosts.is_some(), claimed);
                assert_eq!(end.panel_state().is_some(), claimed);
                end.settle(DOCUMENT, !claimed);
                assert_eq!(end.outcome(&found), HostOutcome::Stayed);
                assert_eq!(end.release(), claimed);
                assert_eq!(end.panel_record(), None);
                assert_eq!(end.panel_state(), None);
                let in_review = ReviewWindow {
                    window_id: PANEL.window_id,
                    app: Some("Preview".into()),
                    origin: origin.into(),
                    disposition: None,
                    off_screen: None,
                };
                let tx = end.transactions.get(7, end.lt).unwrap();
                assert_eq!(tx.review_windows, [in_review]);
                // A later look lists it no second time.
                end.claim(&[], &unknown());
                assert_eq!(end.in_review(), [PANEL.window_id]);
            }
        }
    }
}

#[test]
fn a_panel_that_was_a_handover_stays_like_any_other() {
    let both = [DOCUMENT, DRAFT];
    let all = [DOCUMENT, DRAFT, PANEL];
    for reason in REASONS {
        // Adopted with its app, or with a home of its own.
        for home in [None, Some(host_home())] {
            let mut end = adopted(reason, &both, home);
            let before = end.panel_record().cloned();
            let claimed = end.claim(&all, &unknown());
            assert_eq!(claimed.hosts, Some(Hosts::Every(both.to_vec())));
            assert!(end.panel_record().unwrap().home.is_some());
            end.settle(DOCUMENT, true);
            end.settle(DRAFT, false);
            assert_eq!(end.outcome(&claimed), HostOutcome::Stayed);
            assert!(leaves_untouched(&claimed));
            assert!(end.release());

            // For review, no failure of its own, with the home it had.
            assert_eq!(end.panel_record().cloned(), before);
            assert_eq!(end.panel_state(), None);
            let tx = end.transactions.get(7, end.lt).unwrap();
            let failed = tx.failed_handovers();
            assert_eq!(failed.len(), 1);
            assert_eq!(failed[0].window_id, DRAFT.window_id);
            let in_review = ReviewWindow {
                window_id: PANEL.window_id,
                app: Some("Preview".into()),
                origin: "handedOver".into(),
                disposition: None,
                off_screen: None,
            };
            assert_eq!(tx.review_windows, [in_review]);
            assert!(!end.release());
        }
    }
}

#[test]
fn a_handover_whose_window_is_not_the_ends_stays_unclaimed() {
    // On the agent's draft, or on one of two windows, the draft among them.
    for found in [panel(Some(DRAFT)), unknown()] {
        let mut end = adopted(EndReason::Finished, &[DOCUMENT], None);
        end.displays.claim_on(7, DRAFT, Origin::Launched, None);
        let before = end.panel_record().cloned();
        let left = end.claim(&[DOCUMENT, PANEL], &found);
        assert_eq!(left.hosts, None);
        assert_eq!(end.panel_record().cloned(), before);
        assert_eq!(end.outcome(&left), HostOutcome::Stayed);
        assert!(leaves_untouched(&left));
        end.settle(DOCUMENT, true);
        assert!(end.release());
        assert_eq!(end.panel_record().cloned(), before);
        assert_eq!(end.in_review(), [PANEL.window_id]);
        let tx = end.transactions.get(7, end.lt).unwrap();
        assert_eq!(tx.state(), EndDisplayState::Review);
    }
}
