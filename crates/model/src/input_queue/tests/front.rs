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
    assert!(q.requeue_front(id));
    assert_eq!(q.fronts().count(), 1);
    assert!(q.start_front(id, 2));
    assert!(q.finish_front(id, true, Some(true), 3));
    assert_eq!(q.request(id).unwrap().status, Status::Completed);
    assert!(q.fronts().next().is_none());
}

#[test]
fn a_front_request_waits_out_a_takeover_and_runs_once_detached() {
    let mut q = queue();
    let id = q
        .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 0)
        .unwrap();
    q.takeover(1, true, 1);
    assert!(!q.start_front(id, 2));
    q.takeover(1, false, 3);
    q.detach(id, 4);
    // The same action again attaches it.
    let again = q
        .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 6)
        .unwrap();
    assert_eq!(again, id);
    assert!(q.request(id).unwrap().attached());
    q.detach(id, 6);
    // Its background run may send it with no call waiting.
    assert!(q.start_front(id, 7));
    assert!(q.finish_front(id, false, Some(false), 8));
    assert_eq!(q.request(id).unwrap().status, Status::Stopped(Stop::Failed));
}

#[test]
fn a_front_request_that_ends_before_it_starts_stops_and_leaves_the_line() {
    let mut q = queue();
    let id = q
        .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 0)
        .unwrap();
    q.detach(id, 1);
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
