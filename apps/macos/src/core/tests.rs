use super::repark::execute_repark_writes;
use super::*;
use crate::model::{Rect, WindowTarget};

#[test]
fn repark_writes_skip_timed_out_pid_and_respect_pass_budget() {
    let shifts = vec![
        (
            WindowTarget {
                pid: 10,
                window_id: 1,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ),
        (
            WindowTarget {
                pid: 10,
                window_id: 2,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ),
        (
            WindowTarget {
                pid: 20,
                window_id: 3,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ),
        (
            WindowTarget {
                pid: 30,
                window_id: 4,
            },
            Rect::new(0.0, 0.0, 100.0, 100.0),
        ),
    ];
    let now_ms = std::cell::Cell::new(0u64);
    let mut called = Vec::new();
    let failed = execute_repark_writes(
        &shifts,
        Duration::from_millis(500),
        || Duration::from_millis(now_ms.get()),
        |target, _| {
            called.push(target.window_id);
            match target.window_id {
                1 => {
                    now_ms.set(now_ms.get() + 250);
                    Err(ax::ReparkMoveError::TimedOut)
                }
                3 => {
                    now_ms.set(now_ms.get() + 300);
                    Ok(())
                }
                _ => Ok(()),
            }
        },
    );
    // Window 2 of hung pid 10 was skipped without calling AX; window 3 of pid 20
    // ran and succeeded; window 4 hit the 500ms budget cap and was deferred!
    assert_eq!(called, vec![1, 3]);
    assert_eq!(
        failed.into_iter().map(|t| t.window_id).collect::<Vec<_>>(),
        vec![1, 2, 4]
    );
}

#[test]
fn spare_infos_mark_physically_occupied_spare_without_releasing_it_on_tidy() {
    let raw = vec![(9, (1280.0, 800.0), false), (10, (1280.0, 800.0), false)];
    let counts = HashMap::from([(9, 0usize), (10, 0usize)]);
    let mut physical = HashSet::new();
    physical.insert(9);
    let infos = Core::spare_infos_with(&raw, &[], &counts, &physical, &OldSide::default());
    assert!(!infos[0].has_windows);
    assert!(infos[0].physically_covered);
    assert!(!infos[1].physically_covered);
    // `pick_spare` skips covered spare 9 and hands out clean spare 10 (index 1).
    assert_eq!(
        agent_screen_model::spares::pick_spare(&infos, (1280.0, 800.0)),
        Some(1)
    );
    // `keep_spares` keeps both spares so idle `tidy` causes zero churn (M1).
    assert_eq!(
        agent_screen_model::spares::keep_spares(&infos, true, 3, &[]),
        vec![true, true]
    );
}

#[test]
fn core_session_wiring_reregisters_input_queue_owners_and_rejects_closed_connections() {
    use crate::model::Owner;

    let mut displays = Displays::<()>::default();
    let mut input_queue = agent_screen_model::input_queue::InputQueue::new(
        agent_screen_model::input_queue::Gate::ASK,
    );
    let mut closed = FxHashSet::default();
    let mut closed_order = std::collections::VecDeque::new();
    let mut sessions = FxHashMap::default();

    // Session "s1" creates display 7 on connection 1 and registers in InputQueue.
    let owner1 = Owner {
        session_key: "s1".into(),
        client: "Claude".into(),
        title: "Work".into(),
        connection: 1,
    };
    displays.add(
        7,
        "Agent Screen 1".into(),
        (1280.0, 800.0),
        Some(owner1.clone()),
        (),
    );
    input_queue.register(7, &owner1);
    sessions.insert(1, "s1".into());

    // 1. Overlapping connection 2 joins "s1"; closing connection 1 migrates display 7
    // AND re-registers InputQueue ownership onto connection 2 (`L3` / `RV6`).
    let (started_on_2, _) = Core::begin_session_call_in(
        &mut displays,
        &mut input_queue,
        &closed,
        &mut sessions,
        2,
        Some("s1"),
        None,
        100,
    );
    assert_eq!(started_on_2.as_deref(), Some("s1"));
    assert_eq!(
        Core::reuse_session_display_in(&mut displays, &mut input_queue, &closed, 2, "s1", 100),
        Some(7)
    );
    let marked = Core::disconnect_connection_in(
        &mut displays,
        &mut input_queue,
        &mut closed,
        &mut closed_order,
        &mut sessions,
        1,
        200,
    );
    assert_eq!(marked, 0);
    assert!(input_queue.owner(7, 2).is_ok());
    assert!(input_queue.owner(7, 1).is_err());

    // Closed connection 1 is rejected by begin_session_call_in, reuse_session_display_in,
    // and rebind_session_in (`L3` / `RV6`).
    assert_eq!(
        Core::begin_session_call_in(
            &mut displays,
            &mut input_queue,
            &closed,
            &mut sessions,
            1,
            Some("s1"),
            Some(7),
            210,
        ),
        (None, false)
    );
    assert_eq!(
        Core::reuse_session_display_in(&mut displays, &mut input_queue, &closed, 1, "s1", 210),
        None
    );

    // 2. Closing connection 2 puts display 7 into disconnect grace; a late call on
    // closed connection 2 cannot rebind it, while open connection 3 rebinds display 7
    // AND re-registers InputQueue ownership onto connection 3 (`L3` / `RV6`).
    let marked_2 = Core::disconnect_connection_in(
        &mut displays,
        &mut input_queue,
        &mut closed,
        &mut closed_order,
        &mut sessions,
        2,
        300,
    );
    assert_eq!(marked_2, 1);
    assert!(
        Core::rebind_session_in(&mut displays, &mut input_queue, &closed, "s1", 2, 350).is_empty()
    );
    let (started_on_3, rebound_3) = Core::begin_session_call_in(
        &mut displays,
        &mut input_queue,
        &closed,
        &mut sessions,
        3,
        Some("s1"),
        Some(7),
        400,
    );
    assert_eq!(started_on_3.as_deref(), Some("s1"));
    assert!(rebound_3);
    assert!(input_queue.owner(7, 3).is_ok());
}

#[test]
fn wake_channel_coalesces_many_notifications_without_unbounded_growth() {
    let (tx, mut rx) = wake_channel();
    for _ in 0..10_000 {
        tx.notify();
    }
    let mut drained = 0usize;
    while rx.try_recv().is_ok() {
        drained += 1;
    }
    // `futures::channel::mpsc::channel(1)` caps capacity at 1 + senders (2).
    assert!((1..=2).contains(&drained));
    assert!(rx.try_recv().is_err());

    tx.notify();
    assert!(rx.try_recv().is_ok());
    assert!(rx.try_recv().is_err());
}

#[test]
fn end_transaction_builder_tracks_handovers_turns_and_ineligible_reconciliation() {
    use super::handover::transaction::{
        IneligibleResolution, build_end_transaction, classify_ineligible_handover,
    };
    use crate::model::{EndReason, Home, Origin, Owner};
    use agent_screen_model::end_transaction::{EndDisplayState, EndTransactions, ReviewWindow};

    let mut displays = Displays::<()>::default();
    let owner1 = Owner {
        session_key: "s1".into(),
        client: "Claude".into(),
        title: "Work".into(),
        connection: 1,
    };
    let owner2 = Owner {
        session_key: "s2".into(),
        client: "Codex".into(),
        title: "Peer".into(),
        connection: 2,
    };
    displays.add(7, "Agent 1".into(), (1280.0, 800.0), Some(owner1), ());
    displays.add(8, "Agent 2".into(), (1280.0, 800.0), Some(owner2), ());

    let h_home = WindowTarget {
        pid: 50,
        window_id: 100,
    };
    let h_turn = WindowTarget {
        pid: 51,
        window_id: 101,
    };
    let launched = WindowTarget {
        pid: 52,
        window_id: 102,
    };
    let home = Home {
        display: None,
        frame: Rect::new(20.0, 20.0, 500.0, 400.0),
        workspace: None,
        minimized: false,
        space: None,
    };
    displays.claim_on(7, h_home, Origin::HandedOver, Some(home.clone()));
    displays.claim_on(7, h_turn, Origin::HandedOver, Some(home));
    displays.claim_on(7, launched, Origin::Launched, None);

    let lt = displays.get(7).unwrap().lifetime;
    assert!(displays.end(7, EndReason::Finished));

    let seed = EndSeed {
        review_windows: vec![ReviewWindow {
            window_id: 102,
            app: Some("Login".into()),
            origin: "launched".into(),
            disposition: None,
            off_screen: None,
        }],
        handover_apps: FxHashMap::from_iter([(100, "Notes".into()), (101, "Mail".into())]),
    };
    let (tx, seeded_concurrent) =
        build_end_transaction(&displays, 7, &[101], &[], Some(seed)).unwrap();
    assert!(seeded_concurrent.is_empty());
    assert_eq!(tx.state(), EndDisplayState::Returning);
    assert!(tx.has_returning());
    assert_eq!(tx.returning_ids(), vec![100, 101]);
    assert_eq!(tx.handovers[&100].app.as_deref(), Some("Notes"));
    assert_eq!(tx.handovers[&101].app.as_deref(), Some("Mail"));

    let mut reg = EndTransactions::new();
    assert!(reg.begin(tx));
    assert!(reg.is_returning(7, lt));

    // While a concurrent Take Back is in flight on window 100, classification waits for it.
    assert_eq!(
        classify_ineligible_handover(&displays, 7, lt, 100, true),
        IneligibleResolution::WaitConcurrentReturn
    );
    // Once give_back completes, window 100 classifies as Returned.
    assert!(displays.give_back(7, h_home).is_some());
    assert_eq!(
        classify_ineligible_handover(&displays, 7, lt, 100, false),
        IneligibleResolution::Returned
    );
    reg.update(7, lt, |tx| tx.confirm_returned(100)).unwrap();
    assert!(reg.is_returning(7, lt));

    // Window 101 transfers to display 8 by Window Turn -> classifies as HandedOff, not Returned.
    displays.get_mut(7).unwrap().given.insert(101);
    displays.forget_on(7, 101);
    displays.claim_on(8, h_turn, Origin::HandedOver, None);
    assert_eq!(
        classify_ineligible_handover(&displays, 7, lt, 101, false),
        IneligibleResolution::HandedOff
    );
    reg.update(7, lt, |tx| tx.mark_handed_off(101)).unwrap();

    // All handovers settled; non-handover window 102 keeps display 7 in Review.
    let settled = reg.get(7, lt).unwrap();
    assert_eq!(settled.state(), EndDisplayState::Review);
    assert!(!settled.has_returning());
    assert_eq!(settled.returned_ids(), vec![100]);
    assert!(settled.handed_off.contains(&101));
}

#[test]
fn in_place_transit_parking_transitions_end_transaction_and_survives_lifetime_swap() {
    use super::handover::transaction::{
        IneligibleResolution, build_end_transaction, classify_ineligible_handover,
    };
    use crate::model::{EndReason, Home, Origin, Owner};
    use agent_screen_model::end_transaction::{EndDisplayState, EndTransactions};

    let mut displays = Displays::<()>::default();
    displays.transit.enabled = true;
    let owner = Owner {
        session_key: "s1".into(),
        client: "Codex".into(),
        title: "Transit".into(),
        connection: 1,
    };
    displays.add(9, "Agent 1".into(), (1280.0, 800.0), Some(owner), ());
    let w = WindowTarget {
        pid: 60,
        window_id: 200,
    };
    let home = Home {
        display: None,
        frame: Rect::new(30.0, 30.0, 600.0, 400.0),
        workspace: None,
        minimized: false,
        space: None,
    };
    displays.claim_on(9, w, Origin::HandedOver, Some(home));
    let lt = displays.get(9).unwrap().lifetime;
    assert!(displays.end(9, EndReason::Finished));

    let mut reg = EndTransactions::new();
    let (tx, seeded_concurrent) = build_end_transaction(&displays, 9, &[], &[], None).unwrap();
    assert!(seeded_concurrent.is_empty());
    assert!(reg.begin(tx));
    assert_eq!(reg.get(9, lt).unwrap().state(), EndDisplayState::Returning);

    let candidate = displays.transit_candidate(9, &[w]).unwrap();
    assert!(displays.park_in_transit(&candidate, &[w], 50));
    // Display 9 now has a fresh sessionless Transit lifetime, while the transaction
    // records Transit on display 9 and resolves idempotently for session "s1".
    assert_ne!(displays.get(9).unwrap().lifetime, lt);
    assert_eq!(
        classify_ineligible_handover(&displays, 9, lt, 200, false),
        IneligibleResolution::Transit(9)
    );
    reg.update(9, lt, |tx| tx.confirm_all_parked_in_transit(&[w], 9))
        .unwrap();

    let parked = reg.idempotent_for_display(9, Some("s1"), true).unwrap();
    assert_eq!(parked.state(), EndDisplayState::Transit);
    assert_eq!(parked.transit_display(), Some(9));
    assert_eq!(parked.transit_ids(), vec![200]);
    assert!(parked.returned_ids().is_empty());
}

fn test_owner(key: &str, connection: u64) -> crate::model::Owner {
    crate::model::Owner {
        session_key: key.into(),
        client: "Codex".into(),
        title: "Work".into(),
        connection,
    }
}

fn test_home() -> crate::model::Home {
    crate::model::Home {
        display: None,
        frame: Rect::new(20.0, 20.0, 500.0, 400.0),
        workspace: None,
        minimized: false,
        space: None,
    }
}

#[test]
fn in_flight_take_back_stays_returning_until_success_callback() {
    use super::handover::transaction::{
        IneligibleResolution, build_end_transaction, classify_ineligible_handover,
    };
    use crate::model::{EndReason, Origin};
    use agent_screen_model::end_transaction::{EndDisplayState, EndTransactions};

    let mut displays = Displays::<()>::default();
    displays.add(
        7,
        "Agent 1".into(),
        (1280.0, 800.0),
        Some(test_owner("s1", 1)),
        (),
    );
    let h_ok = WindowTarget {
        pid: 70,
        window_id: 300,
    };
    let launched = WindowTarget {
        pid: 71,
        window_id: 301,
    };
    displays.claim_on(7, h_ok, Origin::HandedOver, Some(test_home()));
    displays.claim_on(7, launched, Origin::Launched, None);

    // User Take Back removes both records before `end_display` snapshots them.
    assert!(displays.give_back(7, h_ok).is_some());
    assert!(displays.give_back(7, launched).is_some());
    let lt7 = displays.get(7).unwrap().lifetime;
    assert!(displays.end(7, EndReason::Finished));

    // Only Handover 300 (not Launched 301) seeds into the transaction as `Returning`.
    let (tx7, seeded7) = build_end_transaction(&displays, 7, &[], &[300, 301], None).unwrap();
    assert_eq!(tx7.state(), EndDisplayState::Returning);
    assert!(tx7.has_returning());
    assert_eq!(tx7.returning_ids(), vec![300]);
    assert_eq!(seeded7, vec![300]);

    let mut reg = EndTransactions::new();
    assert!(reg.begin(tx7));
    assert_eq!(
        classify_ineligible_handover(&displays, 7, lt7, 300, false),
        IneligibleResolution::Returned
    );
    reg.update(7, lt7, |tx| tx.confirm_returned(300)).unwrap();
    let done = reg.get(7, lt7).unwrap();
    assert_eq!(done.state(), EndDisplayState::Returned);
    assert!(!done.has_returning());
    assert_eq!(done.returned_ids(), vec![300]);
}

#[test]
fn in_flight_take_back_fails_when_give_back_restores_record() {
    use super::handover::transaction::build_end_transaction;
    use crate::model::{EndReason, Origin};
    use agent_screen_model::end_transaction::{EndDisplayState, EndTransactions};

    let mut displays = Displays::<()>::default();
    displays.add(
        8,
        "Agent 2".into(),
        (1280.0, 800.0),
        Some(test_owner("s2", 2)),
        (),
    );
    let h_fail = WindowTarget {
        pid: 72,
        window_id: 302,
    };
    displays.claim_on(8, h_fail, Origin::HandedOver, Some(test_home()));

    let given_fail = displays.give_back(8, h_fail).unwrap();
    let lt8 = displays.get(8).unwrap().lifetime;
    assert!(displays.end(8, EndReason::Finished));

    let (tx8, seeded8) = build_end_transaction(&displays, 8, &[], &[302], None).unwrap();
    assert_eq!(tx8.state(), EndDisplayState::Returning);
    assert!(tx8.has_returning());
    assert_eq!(seeded8, vec![302]);

    let mut reg = EndTransactions::new();
    assert!(reg.begin(tx8));
    assert!(displays.give_back_failed_on(8, given_fail));
    assert!(displays.get(8).unwrap().records.contains_key(&302));
    reg.update(8, lt8, |tx| {
        tx.fail(
            302,
            "window did not leave the ended display and stays there for review",
        )
    })
    .unwrap();
    let done = reg.get(8, lt8).unwrap();
    assert_eq!(done.state(), EndDisplayState::Failed);
    assert!(!done.has_returning());
    assert!(done.returned_ids().is_empty());
    assert_eq!(done.failed_handovers().len(), 1);
}

#[test]
fn in_flight_first_window_turn_transfer_defers_source_transaction_until_rollback() {
    use super::handover::transaction::build_end_transaction;
    use crate::model::{EndReason, Origin};
    use agent_screen_model::end_transaction::{
        EndDisplayState, EndTransactions, HandoverReturnState,
    };

    let mut displays = Displays::<()>::default();
    displays.add(
        7,
        "Agent 1".into(),
        (1280.0, 800.0),
        Some(test_owner("s1", 1)),
        (),
    );
    displays.add(
        8,
        "Agent 2".into(),
        (1280.0, 800.0),
        Some(test_owner("s2", 2)),
        (),
    );
    let h_rollback = WindowTarget {
        pid: 80,
        window_id: 400,
    };
    let launched_move = WindowTarget {
        pid: 81,
        window_id: 401,
    };
    displays.claim_on(7, h_rollback, Origin::HandedOver, Some(test_home()));
    displays.claim_on(7, launched_move, Origin::Launched, None);

    // First transfer removes `from`'s record and creates a slot with `away == None`.
    let moved_rb = displays
        .turn_transfer_on_review(7, 8, h_rollback, "Notes", 10, false)
        .unwrap();
    let _moved_launched = displays
        .turn_transfer_on_review(7, 8, launched_move, "Terminal", 11, false)
        .unwrap();
    let slot_rb = displays.turns.slot(400).unwrap();
    assert!(slot_rb.away.is_none());
    assert_eq!(slot_rb.moving_origin, Some(Origin::HandedOver));

    let lt7 = displays.get(7).unwrap().lifetime;
    assert!(displays.end(7, EndReason::Finished));

    // Display 7 defers Handover 400 (and ignores Launched 401) even with `seed == None`.
    let moving7 = displays.turn_leaving(7);
    let (tx7, _) = build_end_transaction(&displays, 7, &moving7, &[], None).unwrap();
    assert_eq!(tx7.state(), EndDisplayState::Returning);
    assert!(tx7.has_returning());
    assert_eq!(tx7.returning_ids(), vec![400]);
    assert_eq!(
        tx7.handovers[&400].state,
        HandoverReturnState::Returning {
            deferred_for_turn: true
        }
    );

    let mut reg = EndTransactions::new();
    assert!(reg.begin(tx7));

    // Rollback restores the Handover record and clears `moving_origin`;
    // the transaction stays `Returning` until the restored Handover finishes returning.
    let tok_rb = moved_rb.move_token.unwrap();
    displays.undo_transfer(moved_rb);
    displays.turns.stop_moving(400, tok_rb);
    assert_eq!(displays.turns.slot(400).unwrap().moving_origin, None);
    assert_eq!(displays.handovers_at_end(7), vec![h_rollback]);
    assert!(reg.is_returning(7, lt7));
    reg.update(7, lt7, |tx| tx.begin_returning(400)).unwrap();
    reg.update(7, lt7, |tx| tx.confirm_returned(400)).unwrap();
    assert_eq!(reg.get(7, lt7).unwrap().state(), EndDisplayState::Returned);
}

#[test]
fn in_flight_first_window_turn_transfer_defers_source_transaction_until_commit() {
    use super::handover::transaction::{
        IneligibleResolution, build_end_transaction, classify_ineligible_handover,
    };
    use crate::model::{EndReason, Origin};
    use agent_screen_model::end_transaction::{EndDisplayState, EndTransactions};

    let mut displays = Displays::<()>::default();
    displays.add(
        8,
        "Agent 2".into(),
        (1280.0, 800.0),
        Some(test_owner("s2", 2)),
        (),
    );
    displays.add(
        9,
        "Agent 3".into(),
        (1280.0, 800.0),
        Some(test_owner("s3", 3)),
        (),
    );
    let h_commit = WindowTarget {
        pid: 82,
        window_id: 402,
    };
    displays.claim_on(9, h_commit, Origin::HandedOver, Some(test_home()));

    let moved_ok = displays
        .turn_transfer_on_review(9, 8, h_commit, "Mail", 12, false)
        .unwrap();
    let lt9 = displays.get(9).unwrap().lifetime;
    assert!(displays.end(9, EndReason::Finished));

    let moving9 = displays.turn_leaving(9);
    let (tx9, _) = build_end_transaction(&displays, 9, &moving9, &[], None).unwrap();
    assert_eq!(tx9.state(), EndDisplayState::Returning);
    assert!(tx9.has_returning());
    assert_eq!(tx9.returning_ids(), vec![402]);

    let mut reg = EndTransactions::new();
    assert!(reg.begin(tx9));

    let tok_ok = moved_ok.move_token;
    let from_lt9 = moved_ok.from_lifetime;
    let rec_ok = Some(moved_ok.record.clone());
    displays.finish_transfer(&moved_ok);
    let _ = displays.turn_moved_if(
        402,
        8,
        agent_screen_model::window_turn::Why::User,
        rec_ok,
        20,
        tok_ok,
        Some(from_lt9),
    );
    assert_eq!(displays.turns.slot(402).unwrap().moving_origin, None);
    assert_eq!(
        classify_ineligible_handover(&displays, 9, lt9, 402, false),
        IneligibleResolution::HandedOff
    );
    reg.update(9, lt9, |tx| tx.mark_handed_off(402)).unwrap();
    let settled = reg.get(9, lt9).unwrap();
    assert_eq!(settled.state(), EndDisplayState::Returned);
    assert!(settled.handed_off.contains(&402));
    assert!(settled.returned_ids().is_empty());
}

#[test]
fn end_transaction_waiters_only_wake_on_settlement_and_prune_closed_senders() {
    use super::handover::transaction::{
        EndWaiters, prune_closed_waiters_in, register_end_transaction_waiter_in, wake_if_settled_in,
    };
    use crate::model::EndReason;
    use agent_screen_model::end_transaction::{EndDisplayTransaction, EndTransactions};

    let w1 = WindowTarget {
        pid: 90,
        window_id: 500,
    };
    let w2 = WindowTarget {
        pid: 91,
        window_id: 501,
    };
    let tx = EndDisplayTransaction::new(
        7,
        1,
        EndReason::Finished,
        Some("s1".into()),
        Vec::new(),
        [
            (w1, Some("Notes".into()), false),
            (w2, Some("Mail".into()), true),
        ],
    );
    let mut reg = EndTransactions::new();
    assert!(reg.begin(tx));
    let mut waiters = EndWaiters::default();

    let mut rx1 = register_end_transaction_waiter_in(&reg, &mut waiters, 7, 1).unwrap();
    let mut rx2 = register_end_transaction_waiter_in(&reg, &mut waiters, 7, 1).unwrap();
    assert_eq!(waiters[&(7, 1)].len(), 2);

    // Completing batch 1 while deferred window 501 is still active must NOT wake waiters.
    reg.update(7, 1, |tx| tx.confirm_returned(500)).unwrap();
    assert_eq!(wake_if_settled_in(&reg, &mut waiters, 7, 1), 0);
    assert_eq!(rx1.try_recv(), Ok(None));
    assert_eq!(rx2.try_recv(), Ok(None));

    // Dropping a timed-out/cancelled waiter is pruned on the next registration.
    drop(rx1);
    let rx3 = register_end_transaction_waiter_in(&reg, &mut waiters, 7, 1).unwrap();
    assert_eq!(waiters[&(7, 1)].len(), 2);

    // Explicit pruning removes all cancelled waiters and clears the empty map entry.
    drop(rx2);
    drop(rx3);
    prune_closed_waiters_in(&mut waiters, 7, 1);
    assert!(!waiters.contains_key(&(7, 1)));

    // Repeated retries against a stuck return never accumulate closed senders.
    for _ in 0..50 {
        let rx = register_end_transaction_waiter_in(&reg, &mut waiters, 7, 1).unwrap();
        assert_eq!(waiters[&(7, 1)].len(), 1);
        drop(rx);
    }
    let mut rx_live = register_end_transaction_waiter_in(&reg, &mut waiters, 7, 1).unwrap();
    assert_eq!(waiters[&(7, 1)].len(), 1);

    // Once the final deferred handover settles, the live waiter wakes and the entry clears.
    reg.update(7, 1, |tx| tx.confirm_returned(501)).unwrap();
    assert_eq!(wake_if_settled_in(&reg, &mut waiters, 7, 1), 1);
    assert_eq!(rx_live.try_recv(), Ok(Some(())));
    assert!(waiters.is_empty());
    assert!(register_end_transaction_waiter_in(&reg, &mut waiters, 7, 1).is_none());
}

#[test]
fn stale_sweep_probe_from_inflight_take_back_never_removes_display_after_failed_restore() {
    use super::handover::transaction::{
        SweepProbe, build_end_transaction, can_sweep_ended_probe, collect_ended_sweep_probes,
    };
    use crate::model::{EndReason, Origin};
    use agent_screen_model::end_transaction::{EndDisplayState, EndTransactions};

    let mut displays = Displays::<()>::default();
    displays.add(
        7,
        "Agent 1".into(),
        (1280.0, 800.0),
        Some(test_owner("s1", 1)),
        (),
    );
    let hidden = WindowTarget {
        pid: 95,
        window_id: 600,
    };
    displays.claim_on(7, hidden, Origin::HandedOver, Some(test_home()));
    let lt = displays.get(7).unwrap().lifetime;

    // 1. User Take Back starts: removes `hidden` from `records` into `returned_records`.
    let given = displays.give_back(7, hidden).unwrap();
    let mut returning_handovers = handover::in_flight::Moves::default();
    returning_handovers.entry((7, lt, 600)).or_default();
    assert!(displays.end(7, EndReason::Finished));
    let (tx, _) = build_end_transaction(&displays, 7, &[], &[600], None).unwrap();
    let mut reg = EndTransactions::new();
    assert!(reg.begin(tx));
    assert!(reg.is_returning(7, lt));

    // Collector skips display 7 while Take Back / transaction is in flight.
    assert!(collect_ended_sweep_probes(&displays, &reg, &returning_handovers).is_empty());

    // Even if a stale probe snapshot was captured before Take Back failed (empty `records`),
    // restoring the record and settling the transaction must reject that stale probe.
    let stale_probe = SweepProbe::from_display(displays.get(7).unwrap());
    assert!(stale_probe.recorded.is_empty());

    // 2. Take Back fails: restores Handover record and settles transaction to `Failed`.
    assert!(displays.give_back_failed_on(7, given));
    returning_handovers.remove(&(7, lt, 600));
    reg.update(7, lt, |tx| {
        tx.fail(
            600,
            "window did not leave the ended display and stays there for review",
        )
    })
    .unwrap();
    assert_eq!(reg.get(7, lt).unwrap().state(), EndDisplayState::Failed);
    assert!(!reg.is_returning(7, lt));

    // 3. Stale probe finishes with zero counts: rejected because record state mutated mid-probe.
    assert!(!can_sweep_ended_probe(
        &displays,
        &reg,
        &returning_handovers,
        &stale_probe,
        Some(0),
        0,
    ));

    // 4. Fresh probe now sees the restored Handover in `recorded` (and not in `not_its`).
    let fresh = collect_ended_sweep_probes(&displays, &reg, &returning_handovers);
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].recorded, vec![hidden]);
    assert!(!fresh[0].not_its.contains(&600));
    assert!(!can_sweep_ended_probe(
        &displays,
        &reg,
        &returning_handovers,
        &fresh[0],
        Some(0),
        1
    ));
    assert!(can_sweep_ended_probe(
        &displays,
        &reg,
        &returning_handovers,
        &fresh[0],
        Some(0),
        0
    ));
}
