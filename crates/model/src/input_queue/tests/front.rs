use super::*;

#[test]
fn a_previewed_front_request_waits_beside_the_owners_approval_request() {
    let mut q = queue();
    let a = owner("a", 1);
    let asking = q
        .enqueue(a.clone(), "drag".into(), "Drag".into(), 0)
        .unwrap();
    let front = q
        .enqueue_front_beside(a.clone(), "click".into(), "Click in Dia".into(), 1)
        .unwrap();
    assert_eq!(q.waiting().map(|r| r.id).collect::<Vec<_>>(), vec![asking]);
    assert_eq!(q.fronts().map(|r| r.id).collect::<Vec<_>>(), vec![front]);
    // A real front request still replaces both.
    q.enqueue_front(a, "key".into(), "Keys in Dia".into(), 2)
        .unwrap();
    assert_eq!(q.waiting().count(), 0);
    assert_eq!(q.fronts().count(), 1);
}

#[test]
fn a_retry_joins_its_front_request_until_it_is_read_replaced_or_withdrawn() {
    let mut q = queue();
    let a = owner("a", 1);
    let op = "elementAction {\"element\":4}";
    assert_eq!(q.retry_of(&a, op, true), None);
    let id = q
        .enqueue_front(a.clone(), op.into(), "Press in Dia".into(), 0)
        .unwrap();
    // Waiting, running, and done in the background: each retry joins it.
    assert_eq!(q.retry_of(&a, op, true), Some(id));
    assert!(q.start_front(id, 1));
    assert_eq!(q.retry_of(&a, op, true), Some(id));
    assert!(q.finish_front(id, true, Some(true), 2));
    assert_eq!(q.retry_of(&a, op, true), Some(id));
    // Another call, another owner or a loan request isn't the retry.
    assert_eq!(q.retry_of(&a, "elementAction {\"element\":5}", true), None);
    assert_eq!(q.retry_of(&owner("b", 2), op, true), None);
    assert_eq!(q.retry_of(&a, op, false), None);
    // Once read, the same call again is a new action.
    q.forget(id);
    assert_eq!(q.retry_of(&a, op, true), None);
    let again = q
        .enqueue_front(a.clone(), op.into(), "Press in Dia".into(), 3)
        .unwrap();
    assert!(q.withdraw(again, &a, 4));
    assert_eq!(q.retry_of(&a, op, true), None);
}

#[test]
fn a_front_request_runs_without_a_grant_and_never_asks() {
    let mut q = queue();
    let id = q
        .enqueue_front(owner("a", 1), "click".into(), "Click in Dia".into(), 0)
        .unwrap();
    // Not a loan: no card asks, and no grant starts it.
    assert_eq!(q.waiting().count(), 0);
    assert!(!q.ready());
    assert_eq!(q.start(1), None);
    assert_eq!(q.fronts().map(|r| r.id).collect::<Vec<_>>(), vec![id]);
    assert!(q.start_front(id, 2));
    assert!(!q.start_front(id, 2));
    // Its app came back to the front before it sent anything.
    assert!(q.requeue_front(id, 2));
    assert_eq!(q.fronts().count(), 1);
    assert!(q.start_front(id, 2));
    assert!(q.finish_front(id, true, Some(true), 3));
    assert_eq!(q.request(id).unwrap().status, Status::Completed);
    assert!(q.fronts().next().is_none());
}

/// Session a's key, waiting for its app to leave the front.
fn waiting_key(q: &mut Queue) -> RequestId {
    q.enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 0)
        .unwrap()
}

/// As `waiting_key`, claimed by the call that waits for it.
fn running_key() -> (Queue, RequestId) {
    let mut q = queue();
    let id = waiting_key(&mut q);
    assert!(q.start_front(id, 1));
    (q, id)
}

/// #698: a call's answer is the last word on its key. Nothing sends it
/// once no call waits, whatever the user's front app does.
#[test]
fn a_detached_front_request_never_starts_until_a_call_waits_again() {
    let mut q = queue();
    let id = waiting_key(&mut q);
    leave(&mut q, id, 1);
    assert!(!q.start_front(id, 2));
    assert_eq!(q.request(id).unwrap().status, Status::Queued);
    // The same action again attaches it.
    let again = waiting_key(&mut q);
    assert_eq!(again, id);
    assert!(q.request(id).unwrap().attached());
    // Not during a Takeover, even so.
    q.takeover(1, true, 3);
    assert!(!q.start_front(id, 4));
    q.takeover(1, false, 5);
    // What the call saw is out of date: another one has to ask.
    assert!(!q.start_front(id, 6));
    q.attach(id, 6);
    assert!(q.start_front(id, 6));
    assert!(q.finish_front(id, false, Some(false), 8));
    assert_eq!(q.request(id).unwrap().status, Status::Stopped(Stop::Failed));
}

#[test]
fn waiters_count_while_a_front_request_runs_and_stops() {
    let (mut q, id) = running_key();
    // A second call joins while the first one's sends it.
    q.attach(id, 2);
    assert_eq!(q.request(id).unwrap().waiters.count(), 2);
    leave(&mut q, id, 3);
    assert_eq!(q.request(id).unwrap().waiters.count(), 1);
    assert!(q.withdraw(id, &owner("a", 1), 4));
    q.attach(id, 5);
    leave(&mut q, id, 6);
    leave(&mut q, id, 7);
    assert_eq!(q.request(id).unwrap().waiters.count(), 0);
}

#[test]
fn withdrawing_a_running_front_request_stops_it_before_it_sends() {
    let (mut q, id) = running_key();
    assert!(q.front_may_send(id));
    assert!(!q.withdraw(id, &owner("b", 2), 2));
    assert!(q.withdraw(id, &owner("a", 1), 2));
    assert_eq!(
        q.request(id).unwrap().status,
        Status::Stopping(Stop::Withdrawn)
    );
    assert!(!q.front_may_send(id));
    // The shared summary still lists it: the front isn't free yet.
    let entries = q.entries(3, |o| o.session.clone());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, "running");
    // Its run lets go: it is over, and sent nothing.
    assert!(q.requeue_front(id, 3));
    let r = q.request(id).unwrap();
    assert_eq!(r.status, Status::Stopped(Stop::Withdrawn));
    assert_eq!((r.sent, r.times.ended), (Some(false), Some(3)));
}

#[test]
fn a_withdrawn_front_request_that_already_sent_reads_completed() {
    let (mut q, id) = running_key();
    assert!(q.withdraw(id, &owner("a", 1), 2));
    assert!(q.finish_front(id, true, Some(true), 3));
    let r = q.request(id).unwrap();
    assert_eq!((r.status, r.sent), (Status::Completed, Some(true)));
}

#[test]
fn a_withdrawn_front_request_that_failed_stays_withdrawn_and_says_what_it_sent() {
    // Nothing, part of it, or its run can't tell.
    for sent in [Some(false), Some(true), None] {
        let (mut q, id) = running_key();
        assert!(q.withdraw(id, &owner("a", 1), 2));
        assert!(q.finish_front(id, false, sent, 3));
        let r = q.request(id).unwrap();
        assert_eq!(r.status, Status::Stopped(Stop::Withdrawn));
        assert_eq!((r.sent, r.times.ended), (sent, Some(3)));
    }
}

#[test]
fn a_front_request_withdrawn_mid_run_is_never_requeued() {
    let (mut q, id) = running_key();
    assert!(q.withdraw(id, &owner("a", 1), 2));
    assert!(q.requeue_front(id, 3));
    assert!(q.fronts().next().is_none());
    assert!(q.request(id).unwrap().attached());
    assert!(!q.start_front(id, 4));
    assert!(!q.requeue_front(id, 5));
    assert!(!q.withdraw(id, &owner("a", 1), 6));
}

#[test]
fn a_takeover_after_the_claim_blocks_the_send() {
    let (mut q, id) = running_key();
    q.takeover(1, true, 2);
    assert!(!q.front_may_send(id));
    // Its run lets go, and it waits the Takeover out: not left running.
    assert!(q.requeue_front(id, 3));
    let r = q.request(id).unwrap();
    assert_eq!((r.status, r.times.started), (Status::Queued, None));
    assert!(!q.start_front(id, 4));
    q.takeover(1, false, 5);
    assert!(!q.start_front(id, 6));
    q.attach(id, 6);
    assert!(q.start_front(id, 6));
    assert!(q.front_may_send(id));
    // Another display's Takeover, or one that is over, blocks nothing.
    q.takeover(2, true, 7);
    assert!(q.front_may_send(id));
    // Its display ended: its owner is no longer current.
    q.end_display(1, 8);
    assert!(!q.front_may_send(id));
}

#[test]
fn only_a_running_front_request_may_send() {
    let mut q = queue();
    let id = waiting_key(&mut q);
    assert!(!q.front_may_send(id));
    assert!(!q.front_may_send(99));
    let drag = add(&mut q, "b", 2, "drag", 1);
    assert!(q.allow(q.approval(), 2));
    assert_eq!(q.start(3), Some(drag));
    assert!(!q.front_may_send(drag), "a loan goes by may_send");
    assert!(q.start_front(id, 4));
    assert!(q.finish_front(id, true, Some(true), 5));
    assert!(!q.front_may_send(id));
}

#[test]
fn a_front_request_stopping_as_its_display_ends_is_over() {
    let (mut q, id) = running_key();
    assert!(q.withdraw(id, &owner("a", 1), 2));
    q.end_display(1, 3);
    let r = q.request(id).unwrap();
    assert!(r.status.terminal(), "{:?}", r.status);
    assert_eq!(r.sent, None);
}

#[test]
fn a_read_front_request_is_not_the_next_ones_answer() {
    let (mut q, id) = running_key();
    // Two calls wait for it; the first reads that it ran.
    q.attach(id, 2);
    assert!(q.finish_front(id, true, Some(true), 3));
    q.read_front(id);
    leave(&mut q, id, 4);
    // The same key again is a new key, and the second call still finds
    // what came of the first one.
    let next = waiting_key(&mut q);
    assert_ne!(next, id);
    assert_eq!(q.request(id).unwrap().status, Status::Completed);
    // Once that call has left too, the next action drops it.
    leave(&mut q, id, 5);
    q.replace_fronts(&owner("a", 1));
    assert!(q.request(id).is_none());
}

#[test]
fn a_front_request_that_ends_before_it_starts_stops_and_leaves_the_line() {
    let mut q = queue();
    let id = q
        .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 0)
        .unwrap();
    leave(&mut q, id, 1);
    // It lapsed, or its click's window changed, while still queued.
    assert!(!q.finish_front(id, true, Some(true), 2));
    assert!(q.finish_front(id, false, Some(false), 2));
    assert_eq!(q.request(id).unwrap().status, Status::Stopped(Stop::Failed));
    assert!(q.fronts().next().is_none());
    // Nothing sends it later.
    assert!(!q.start_front(id, 3));
}

#[test]
fn a_newer_action_replaces_a_waiting_front_request() {
    let mut q = queue();
    let first = q
        .enqueue_front(owner("a", 1), "click 1".into(), "Click".into(), 0)
        .unwrap();
    let second = q
        .enqueue_front(owner("a", 1), "click 2".into(), "Click".into(), 1)
        .unwrap();
    // Replaced, it is forgotten: nothing reads it any more.
    assert!(q.request(first).is_none());
    // The same owner's action that went in another way replaces it too.
    q.replace_fronts(&owner("a", 1));
    assert!(q.request(second).is_none());
    let third = q
        .enqueue_front(owner("a", 1), "click 3".into(), "Click".into(), 2)
        .unwrap();
    // Another session's request stays.
    let other = q
        .enqueue_front(owner("b", 2), "click 1".into(), "Click".into(), 2)
        .unwrap();
    let drag = add(&mut q, "a", 1, "drag", 3);
    assert!(q.request(third).is_none());
    assert_eq!(q.request(other).unwrap().status, Status::Queued);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
}

#[test]
fn replaced_and_withdrawn_front_requests_never_fill_the_session() {
    let mut q = queue();
    let a = owner("a", 1);
    for n in 0..(MAX_SESSION_REQUESTS as u64 * 2) {
        let id = q
            .enqueue_front(a.clone(), format!("key {n}"), "Keys".into(), n)
            .unwrap();
        if n % 2 == 0 {
            assert!(q.withdraw(id, &a, n));
            // Its call hears so and leaves.
            leave(&mut q, id, n);
        }
    }
    assert!(q.requests().count() <= 2);
    // A drag still goes in.
    add(&mut q, "a", 1, "drag", 1000);
}

#[test]
fn a_front_request_stops_with_its_display_and_can_be_withdrawn() {
    let mut q = queue();
    let a = q
        .enqueue_front(owner("a", 1), "click".into(), "Click".into(), 0)
        .unwrap();
    let b = q
        .enqueue_front(owner("b", 2), "click".into(), "Click".into(), 0)
        .unwrap();
    let approval = q.approval();
    assert!(q.withdraw(a, &owner("a", 1), 1));
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopped(Stop::Withdrawn)
    );
    // No approval card was showing, so none is invalidated.
    assert_eq!(q.approval(), approval);
    q.end_display(2, 2);
    assert_eq!(
        q.request(b).unwrap().status,
        Status::Stopped(Stop::DisplayEnded)
    );
}
