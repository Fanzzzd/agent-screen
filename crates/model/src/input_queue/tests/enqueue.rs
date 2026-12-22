use super::*;

#[test]
fn retries_keep_their_place_and_their_result() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    assert_eq!(add(&mut q, "a", 1, "drag", 60_000), a);
    assert_eq!(q.waiting().count(), 1);
    assert!(!q.forget(a));
    q.decline(q.approval(), 0);
    assert_eq!(add(&mut q, "a", 1, "drag", 60_001), a);
    assert_eq!(q.request(a).unwrap().status, Status::Declined);
    assert_eq!(q.waiting().count(), 0);
    assert!(q.forget(a));
}

#[test]
fn a_replaced_or_withdrawn_token_is_requested_afresh_and_keeps_its_history() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "A", 0);
    let b = add(&mut q, "a", 1, "B", 1);
    let a2 = add(&mut q, "a", 1, "A", 2);
    assert_ne!(a2, a, "A->B->A must not return the replaced A");
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopped(Stop::Replaced)
    );
    assert_eq!(
        q.request(b).unwrap().status,
        Status::Stopped(Stop::Replaced)
    );
    assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![a2]);
    assert_eq!(
        add(&mut q, "a", 1, "A", 3),
        a2,
        "a retry finds the newest A"
    );
    assert!(q.withdraw(a2, &owner("a", 1), 4));
    for unrun in [a, b, a2] {
        assert_eq!(q.request(unrun).unwrap().sent, Some(false));
    }
    let a3 = add(&mut q, "a", 1, "A", 5);
    assert_ne!(a3, a2);
    assert_eq!(
        q.request(a2).unwrap().status,
        Status::Stopped(Stop::Withdrawn)
    );
    assert_eq!(add(&mut q, "a", 1, "A", 6), a3);
    assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![a3]);
}

#[test]
fn declined_and_completed_tokens_stay_sticky_after_another_request() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "A", 0);
    q.decline(q.approval(), 0);
    add(&mut q, "a", 1, "B", 1);
    assert_eq!(add(&mut q, "a", 1, "A", 2), a);
    assert_eq!(q.request(a).unwrap().status, Status::Declined);
    q.decline(q.approval(), 0);
    let c = add(&mut q, "b", 2, "C", 3);
    assert!(q.allow(q.approval(), 3));
    assert_eq!(q.start(3), Some(c));
    assert!(q.finish(c, 4));
    add(&mut q, "b", 2, "D", 5);
    assert_eq!(add(&mut q, "b", 2, "C", 6), c);
    assert_eq!(q.request(c).unwrap().status, Status::Completed);
}

#[test]
fn one_session_reaches_its_own_cap_without_filling_the_queue() {
    let mut q = queue();
    let mut last = 0;
    for n in 0..MAX_SESSION_REQUESTS {
        last = add(&mut q, "a", 1, &format!("drag{n}"), 0);
    }
    assert_eq!(
        q.enqueue(owner("a", 1), "more".into(), "Drag".into(), 0),
        Err(EnqueueError::SessionFull)
    );
    // Retrying a request it still has needs no new room.
    assert_eq!(
        add(
            &mut q,
            "a",
            1,
            &format!("drag{}", MAX_SESSION_REQUESTS - 1),
            0
        ),
        last
    );
    assert!(
        q.enqueue(owner("b", 2), "drag".into(), "Drag".into(), 0)
            .is_ok()
    );
    assert_eq!(
        q.request(1).unwrap().status,
        Status::Stopped(Stop::Replaced)
    );
    // Releasing its kept results makes room again.
    for id in 1..last {
        assert!(q.forget(id));
    }
    assert!(add(&mut q, "a", 1, "after", 1) > last);
}

#[test]
fn done_takes_no_request_id_and_wait_and_withdraw_need_one() {
    // done forgets the session's results: a request id after it would
    // name a request that no longer exists.
    assert!(Action::parse("done", Some(3)).is_err());
    assert_eq!(Action::parse("done", None), Ok(Action::Done));
    assert_eq!(Action::parse("wait", Some(3)), Ok(Action::Wait(3)));
    assert!(Action::parse("wait", None).is_err());
    assert_eq!(Action::parse("withdraw", Some(3)), Ok(Action::Withdraw(3)));
    assert!(Action::parse("withdraw", None).is_err());
    assert_eq!(Action::parse("status", None), Ok(Action::Status(None)));
    assert_eq!(
        Action::parse("status", Some(3)),
        Ok(Action::Status(Some(3)))
    );
    assert_eq!(Action::parse("request", None), Ok(Action::Request));
    assert!(Action::parse("cancel", Some(3)).is_err());
}

#[test]
fn request_limit_does_not_prevent_polling_or_cancellation() {
    let mut q = queue();
    for (session, display) in [("d", 4), ("e", 5)] {
        assert!(
            q.register(session.into(), owner(session, display).connection, display)
                .is_some()
        );
    }
    for (session, display) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
        for n in 0..MAX_SESSION_REQUESTS {
            add(&mut q, session, display, &format!("drag{n}"), 0);
        }
    }
    assert_eq!(q.requests().count(), MAX_REQUESTS);
    assert_eq!(
        q.enqueue(owner("e", 5), "drag".into(), "Drag".into(), 0),
        Err(EnqueueError::Full)
    );
    assert_eq!(
        q.enqueue(owner("a", 1), "more".into(), "Drag".into(), 0),
        Err(EnqueueError::SessionFull)
    );
    let newest = MAX_SESSION_REQUESTS as u64;
    assert_eq!(
        add(&mut q, "a", 1, &format!("drag{}", newest - 1), 0),
        newest
    );
    q.disconnect(owner("a", 1).connection, 1);
    assert_eq!(q.waiting().count(), 3);
    for id in 1..=newest {
        assert!(q.forget(id));
    }
    assert!(
        q.enqueue(owner("e", 5), "drag".into(), "Drag".into(), 2)
            .is_ok()
    );
}

#[test]
fn reconnecting_a_session_does_not_inherit_its_old_requests() {
    let mut q = queue();
    let before = owner("a", 1);
    let old = add(&mut q, "a", 1, "drag", 0);
    q.disconnect(before.connection, 1);
    let after = q.register("a".into(), before.connection + 100, 1).unwrap();
    let new = q
        .enqueue(after.clone(), "drag".into(), "Drag".into(), 2)
        .unwrap();
    assert_ne!(old, new);
    assert_eq!(
        q.request(old).unwrap().status,
        Status::Stopped(Stop::Disconnected)
    );
    assert_eq!(
        q.enqueue(before.clone(), "late".into(), "Drag".into(), 3),
        Err(EnqueueError::Closed)
    );
    q.allow(q.approval(), 3);
    assert_eq!(q.start(3), Some(new));
    assert!(!q.may_send(new, &before));
    assert!(q.may_send(new, &after));
}

#[test]
fn a_reused_display_rejects_late_work_from_its_previous_lifetime() {
    let mut q = queue();
    let before = owner("a", 1);
    q.end_display(1, 0);
    assert_eq!(
        q.enqueue(before.clone(), "late".into(), "Drag".into(), 1),
        Err(EnqueueError::Closed)
    );
    let after = q
        .register(before.session.clone(), before.connection, 1)
        .unwrap();
    assert_ne!(before, after);
    assert_eq!(
        q.enqueue(before, "later".into(), "Drag".into(), 2),
        Err(EnqueueError::Closed)
    );
    assert!(
        q.enqueue(after.clone(), "new".into(), "Drag".into(), 2)
            .is_ok()
    );
    q.disconnect(after.connection, 3);
    assert!(
        q.register(after.session.clone(), after.connection, 1)
            .is_none()
    );
}

#[test]
fn a_new_action_replaces_the_same_sessions_queued_one() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    let a2 = add(&mut q, "a", 1, "drag2", 1);
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopped(Stop::Replaced)
    );
    assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![b, a2]);
}

#[test]
fn a_detached_request_waits_without_running_or_keeping_the_grant_busy() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    leave(&mut q, a, 1);
    assert!(q.allow(q.approval(), 1));
    assert_eq!(q.start(1), Some(b));
    q.finish(b, 2);
    assert_eq!(q.start(3), None);
    assert!(q.tick(2 + IDLE_MS));
    restored(&mut q);
    assert_eq!(add(&mut q, "a", 1, "drag", 2 + IDLE_MS), a);
    assert!(q.allow(q.approval(), 3 + IDLE_MS));
    assert_eq!(q.start(3 + IDLE_MS), Some(a));
}

#[test]
fn a_card_from_a_withdrawn_batch_cannot_approve_a_later_request() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let card = q.approval();
    assert!(q.withdraw(a, &owner("a", 1), 1));
    add(&mut q, "b", 2, "drag", 2);
    assert!(!q.allow(card, 3));
    assert!(q.allow(q.approval(), 3));
}

#[test]
fn a_card_from_an_ended_owner_cannot_approve_a_later_request() {
    for disconnected in [false, true] {
        let mut q = queue();
        add(&mut q, "a", 1, "drag", 0);
        let card = q.approval();
        if disconnected {
            q.disconnect(owner("a", 1).connection, 1);
        } else {
            q.end_display(1, 1);
        }
        add(&mut q, "b", 2, "drag", 2);
        assert!(!q.allow(card, 3));
    }
}

#[test]
fn owner_and_requests_expose_registration_and_every_request() {
    let mut q = queue();
    assert_eq!(q.owner(1), Some(&owner("a", 1)));
    assert_eq!(q.owner(9), None);
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.decline(q.approval(), 0);
    assert_eq!(q.requests().map(|r| r.id).collect::<Vec<_>>(), vec![a, b]);
    q.end_display(1, 1);
    assert_eq!(q.owner(1), None);
}

#[test]
fn withdraw_rejects_another_owner_and_a_previous_lifetime() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    assert!(!q.withdraw(a, &owner("b", 2), 1));
    assert!(!q.withdraw(a + 100, &owner("a", 1), 1));
    q.end_display(1, 1);
    let after = q.register("a".into(), owner("a", 1).connection, 1).unwrap();
    let new = q
        .enqueue(after.clone(), "drag".into(), "Drag".into(), 2)
        .unwrap();
    assert!(!q.withdraw(new, &owner("a", 1), 3));
    assert_eq!(q.request(new).unwrap().status, Status::Queued);
    assert!(q.withdraw(new, &after, 3));
}

#[test]
fn withdrawing_a_queued_request_stops_it_and_keeps_others_queued() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    assert!(q.allow(q.approval(), 0));
    assert!(q.withdraw(a, &owner("a", 1), 1));
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopped(Stop::Withdrawn)
    );
    assert!(!q.withdraw(a, &owner("a", 1), 1));
    assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![b]);
    assert!(q.grant().is_some());
    assert_eq!(q.start(2), Some(b));
    assert!(q.forget(a));
}

#[test]
fn withdrawing_a_running_request_keeps_the_cleanup_fence() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.allow(q.approval(), 0);
    assert_eq!(q.start(0), Some(a));
    assert!(!q.withdraw(a, &owner("b", 2), 1));
    assert!(q.may_send(a, &owner("a", 1)));
    assert!(q.withdraw(a, &owner("a", 1), 1));
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopping(Stop::Withdrawn)
    );
    assert!(!q.may_send(a, &owner("a", 1)));
    assert_eq!(q.active().map(|r| r.id), Some(a));
    assert_eq!(q.start(2), None);
    assert!(!q.forget(a));
    assert!(!q.withdraw(a, &owner("a", 1), 2));
    assert!(q.finish(a, 3));
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopped(Stop::Withdrawn)
    );
    // b's share of the grant survives a's withdrawal.
    assert!(q.grant().is_some());
    assert_eq!(q.start(3), Some(b));
}

#[test]
fn withdrawing_the_last_request_leaves_the_grant_to_idle_normally() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    q.finish(a, 1);
    q.done(&owner("a", 1), 1);
    assert!(q.withdraw(b, &owner("b", 2), 2));
    assert!(q.grant().is_some());
    assert!(!q.tick(2 + IDLE_MS - 1));
    assert!(q.tick(2 + IDLE_MS));
    assert!(q.pending_end().unwrap().restore);
}

/// #342: an `input_queue wait` that timed out detached a request the
/// call that asked for it still waited on.
#[test]
fn a_request_is_detached_only_when_its_last_waiting_call_leaves() {
    // The asking call times out first, then the wait.
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.attach(a, 1);
    leave(&mut q, a, 2);
    assert!(q.request(a).unwrap().attached(), "the wait still waits");
    assert!(q.runnable(q.request(a).unwrap()));
    leave(&mut q, a, 3);
    assert!(!q.request(a).unwrap().attached());
    assert!(!q.runnable(q.request(a).unwrap()));
    // The wait times out first, then the asking call.
    let mut q = queue();
    let b = add(&mut q, "b", 2, "drag", 0);
    q.attach(b, 1);
    leave(&mut q, b, 2);
    assert!(
        q.request(b).unwrap().attached(),
        "the asking call still waits"
    );
    leave(&mut q, b, 3);
    assert!(!q.request(b).unwrap().attached());
    // A detach past the last waiter changes nothing; a retry attaches
    // again.
    leave(&mut q, b, 4);
    assert_eq!(q.request(b).unwrap().waiters.count(), 0);
    assert_eq!(add(&mut q, "b", 2, "drag", 5), b);
    assert!(q.request(b).unwrap().attached());
}

#[test]
fn an_attached_retry_at_the_idle_deadline_does_not_revive_the_grant() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    leave(&mut q, b, 0);
    q.finish(a, 1);
    assert_eq!(add(&mut q, "b", 2, "drag", 1 + IDLE_MS), b);
    assert!(q.grant().is_none());
    assert_eq!(q.start(1 + IDLE_MS), None);
    assert!(q.request(b).unwrap().attached());
    restored(&mut q);
    assert!(q.allow(q.approval(), 2 + IDLE_MS));
    assert_eq!(q.start(2 + IDLE_MS), Some(b));
}

#[test]
fn an_attached_retry_before_the_deadline_keeps_the_grant() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    leave(&mut q, b, 0);
    q.finish(a, 1);
    assert_eq!(add(&mut q, "b", 2, "drag", IDLE_MS), b);
    assert!(q.grant().is_some());
    assert_eq!(q.start(IDLE_MS + 5), Some(b));
}

#[test]
fn rebind_owner_switches_connection_for_same_session_and_rejects_other_or_closed() {
    let mut q = Queue::default();
    let o1 = q.register("sess-a".into(), 10, 1).unwrap();
    let req = q
        .enqueue(o1.clone(), "direct-click".into(), "Click".into(), 100)
        .unwrap();
    // Another session cannot steal the display.
    assert_eq!(q.rebind_owner("sess-b", 20, 1, 150), None);
    // Same session rebinding to a new open connection succeeds and stops
    // the previous connection's waiting request.
    let o2 = q.rebind_owner("sess-a", 20, 1, 200).unwrap();
    assert_eq!(o2.connection, 20);
    assert_eq!(o2.session, "sess-a");
    assert_ne!(o2.generation, o1.generation);
    assert_eq!(q.owner(1), Some(&o2));
    assert_eq!(
        q.request(req).unwrap().status,
        Status::Stopped(Stop::Disconnected)
    );
    // Closed connection is refused.
    q.disconnect(30, 250);
    assert_eq!(q.rebind_owner("sess-a", 30, 1, 260), None);
}

fn peer(o: &Owner) -> String {
    format!("Peer-{}", o.display)
}

#[test]
fn shared_queue_entries_intent_and_defer_after_peer() {
    let mut q = queue();
    let r1 = add(&mut q, "a", 1, "dock click", 1_000);
    let r2 = add(&mut q, "b", 2, "outlook drag", 2_000);
    assert!(q.set_intent(r1, &owner("a", 1), Some("1 Dock click"), Some(5)));
    assert!(q.set_intent(r2, &owner("b", 2), Some("30 s in Outlook"), Some(30)));

    let before = q.entries(5_000, peer);
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].peer, "Peer-1");
    assert_eq!(before[0].purpose.as_deref(), Some("1 Dock click"));
    assert_eq!(before[0].s, 4);
    assert_eq!(before[0].expect_s, Some(5));
    assert_eq!(before[0].state, "waiting");
    assert_eq!(before[0].to_json()["s"], 4);
    assert_eq!(before[0].to_json()["expectS"], 5);

    // Session A defers behind Peer-2.
    let card_before = q.approval();
    assert!(q.defer_after(r1, &owner("a", 1), "Peer-2".into(), |o| o.display == 2));
    assert_ne!(q.approval(), card_before);
    let after = q.entries(6_000, peer);
    assert_eq!(after[0].peer, "Peer-2");
    assert_eq!(after[1].peer, "Peer-1");
    assert_eq!(after[1].state, "deferred");

    // Allow + start executes Peer-2 first, then deferred Peer-1.
    assert!(q.allow(q.approval(), 6_000));
    assert_eq!(q.start(6_000), Some(r2));
    let running = q.entries(7_000, peer);
    assert_eq!(running[0].peer, "Peer-2");
    assert_eq!(running[0].state, "running");
    assert_eq!(running[1].peer, "Peer-1");
    assert_eq!(running[1].state, "deferred");
}

#[test]
fn front_blocked_requests_appear_in_the_shared_queue() {
    let mut q = queue();
    // Front-blocked requests (which bypass the grant FIFO) also appear in
    // the shared queue summary as `waiting_for_app`.
    let front_id = q
        .enqueue_front(
            owner("c", 3),
            "op-front".into(),
            "click front".into(),
            7_000,
        )
        .unwrap();
    assert!(q.set_intent(front_id, &owner("c", 3), Some("front click"), Some(5)));
    let with_front = q.entries(9_000, peer);
    let front_entry = with_front
        .iter()
        .find(|e| e.peer == "Peer-3")
        .expect("front-blocked entry present");
    assert_eq!(front_entry.state, "waiting_for_app");
    assert_eq!(front_entry.purpose.as_deref(), Some("front click"));
    assert_eq!(front_entry.s, 2);
    assert_eq!(front_entry.expect_s, Some(5));

    // Once the front request starts, it remains visible as `running`.
    assert!(q.start_front(front_id, 10_000));
    let front_running = q.entries(11_000, peer);
    let running_entry = front_running
        .iter()
        .find(|e| e.peer == "Peer-3")
        .expect("running front entry present");
    assert_eq!(running_entry.state, "running");
    assert_eq!(running_entry.purpose.as_deref(), Some("front click"));
    assert_eq!(running_entry.expect_s, Some(5));

    // Requeuing returns it to `waiting_for_app`; finishing removes it.
    q.requeue_front(front_id, 120);
    let requeued = q.entries(12_000, peer);
    assert_eq!(
        requeued
            .iter()
            .find(|e| e.peer == "Peer-3")
            .map(|e| e.state),
        Some("waiting_for_app")
    );
    assert!(q.start_front(front_id, 13_000));
    q.finish_front(front_id, true, Some(true), 14_000);
    assert!(!q.entries(14_000, peer).iter().any(|e| e.peer == "Peer-3"));
}
