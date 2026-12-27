//! A front request's run and the calls that wait for it: what stops the
//! input that has not gone out yet, and who still reads how it ended.

use super::*;
use crate::input_queue::Seat;

fn key_x() -> Front {
    let params = serde_json::json!({ "displayId": 1, "keys": "x" });
    front(FrontMethod::Key, params, 42, "Dia")
}

fn waiting(input: &mut InputQueue, who: &Owner) -> (RequestId, Option<Seat>) {
    let id = submit_front(input, who, "key x", "Keys in Dia", key_x());
    let seat = input.submitter_seat(id);
    assert!(seat.is_some());
    (id, seat)
}

fn stopped_and_sent(input: &InputQueue, who: &Owner, id: RequestId) -> (String, Option<bool>) {
    let r = req_status(input, who, id);
    (
        r["state"].as_str().unwrap_or("gone").to_string(),
        r["sent"].as_bool(),
    )
}

#[test]
fn withdrawing_during_a_runs_preparation_stops_its_input() {
    let (mut input, a) = one();
    let (id, mut seat) = waiting(&mut input, &a);
    let stop = input.claim_front(id, false, &mut seat).unwrap();
    assert!(!stop.load(Ordering::Acquire) && seat.is_some());
    // The run still looks for its window: nothing went out.
    let mut withdraws = input.attach(id);
    assert_eq!(input.withdraw(&a, id), Ok(true));
    assert!(stop.load(Ordering::Acquire));
    input.requeue_front(id);
    assert!(!input.wait_look(Some(id), true, &mut withdraws, false, false));
    assert_eq!(
        stopped_and_sent(&input, &a, id),
        ("stopped".into(), Some(false))
    );
}

#[test]
fn a_takeover_during_a_runs_preparation_stops_it_even_once_handed_back() {
    let (mut input, a) = one();
    let (id, mut seat) = waiting(&mut input, &a);
    let stop = input.claim_front(id, false, &mut seat).unwrap();
    input.takeover(1, true);
    assert!(stop.load(Ordering::Acquire));
    input.takeover(1, false);
    // What the user did there since is not what the agent saw: its call
    // leaves, and only one that comes now may start it.
    assert!(stop.load(Ordering::Acquire));
    input.requeue_front(id);
    assert!(input.outdated(id, seat.as_ref()));
    assert!(!input.wait_look(Some(id), true, &mut seat, false, false));
    assert!(seat.is_none());
    assert_eq!(state(&input, &a, id), "waiting_for_app");
    // The next run has a stop of its own.
    let mut seat = input.attach(id);
    let next = input.claim_front(id, false, &mut seat).unwrap();
    assert!(!next.load(Ordering::Acquire));
}

#[test]
fn no_call_from_before_a_takeover_starts_the_action_after_it() {
    let (mut input, a) = one();
    let (id, mut runs) = waiting(&mut input, &a);
    let mut waits = input.attach(id);
    assert!(input.claim_front(id, false, &mut runs).is_some());
    // The user has the display for less than the other call's tick.
    input.takeover(1, true);
    let mut during = input.attach(id);
    input.takeover(1, false);
    input.requeue_front(id);

    // No hold or mode counts them either, and none can start it.
    assert_eq!(req_status(&input, &a, id)["waitingOn"], "detached");
    assert!(!input.start_front(id));
    for seat in [&mut runs, &mut waits, &mut during] {
        assert!(input.outdated(id, seat.as_ref()));
        assert!(input.claim_front(id, false, seat).is_none());
        // Its claim refused, it still has to leave.
        assert!(seat.is_some());
    }

    // A call that comes now may, and one from before still can't.
    let mut comes = input.attach(id);
    assert!(input.claim_front(id, false, &mut waits).is_none());
    assert!(!input.outdated(id, comes.as_ref()));
    for seat in [&mut runs, &mut waits, &mut during] {
        assert!(!input.wait_look(Some(id), true, seat, false, false));
        assert!(seat.is_none());
    }
    // The ones that left took no place but their own.
    let waiters = &input.queue.request(id).unwrap().waiters;
    assert_eq!((waiters.current(), waiters.count()), (1, 1));
    assert!(input.wait_look(Some(id), true, &mut comes, false, false));
    assert!(input.claim_front(id, false, &mut comes).is_some());
}

#[test]
fn a_call_from_before_a_takeover_still_reads_how_the_run_it_cut_ended() {
    let (mut input, a) = one();
    let (id, mut runs) = waiting(&mut input, &a);
    let mut waits = input.attach(id);
    assert!(input.claim_front(id, false, &mut runs).is_some());
    input.takeover(1, true);
    input.takeover(1, false);
    // Two of five keys went out before it.
    let cut = Err(("takeover", "2 of 5 keys".to_string()));
    input.finish_front(id, Some("2 of 5 keys".into()), Some(true));
    input.keep_outcome(id, cut.clone());
    assert_eq!(input.read_front(id, &mut runs), Some(cut.clone()));
    input.replace_fronts(&a);
    input.done(&a);
    assert_eq!(input.read_front(id, &mut waits), Some(cut));
    assert!(input.queue.request(id).is_none());
}

#[test]
fn a_run_whose_app_came_back_to_the_front_first_waits_on() {
    let (mut input, a) = one();
    let (id, mut seat) = waiting(&mut input, &a);
    let stop = input.claim_front(id, false, &mut seat).unwrap();
    // No Takeover cut it short, so the call goes on waiting. What is left
    // of the run still sends nothing.
    input.requeue_front(id);
    assert!(stop.load(Ordering::Acquire));
    assert!(input.wait_look(Some(id), true, &mut seat, false, false));
}

#[test]
fn a_run_whose_display_or_session_ends_stops() {
    let ends: [fn(&mut InputQueue); 2] = [|q| q.end_display(1), |q| q.disconnect(1)];
    for end in ends {
        let (mut input, a) = one();
        let (id, mut seat) = waiting(&mut input, &a);
        let stop = input.claim_front(id, false, &mut seat).unwrap();
        end(&mut input);
        assert!(stop.load(Ordering::Acquire));
    }
}

#[test]
fn a_look_that_outlasts_the_deadline_leaves_instead_of_starting() {
    let (mut input, a) = one();
    let (id, mut seat) = waiting(&mut input, &a);
    // In time as the pass began, and late once the screen was compared.
    assert!(input.wait_look(Some(id), true, &mut seat, false, false));
    assert!(input.claim_front(id, true, &mut seat).is_none());
    assert!(seat.is_none());
    let r = req_status(&input, &a, id);
    assert_eq!(r["state"], "waiting_for_app");
    assert_eq!(r["waitingOn"], "detached");
    // Another call that still waits may start it.
    let mut again = input.attach(id);
    assert!(input.claim_front(id, false, &mut again).is_some());
}

#[test]
fn a_late_look_from_before_a_takeover_hears_of_the_takeover_not_of_the_deadline() {
    let (mut input, a) = one();
    let (id, mut seat) = waiting(&mut input, &a);
    assert!(input.may_decide(id, seat.as_ref()));
    input.takeover(1, true);
    input.takeover(1, false);
    assert!(input.claim_front(id, true, &mut seat).is_none());
    // It keeps its seat, so its next look sees that it is out of date.
    assert!(input.outdated(id, seat.as_ref()));
    assert!(!input.may_decide(id, seat.as_ref()) && !input.may_decide(id, None));
    let comes = input.attach(id);
    assert!(input.may_decide(id, comes.as_ref()));
}

#[test]
fn a_late_look_leaves_the_request_to_a_call_that_still_waits() {
    let (mut input, a) = one();
    let (id, mut late) = waiting(&mut input, &a);
    let mut waits = input.attach(id);
    assert!(input.claim_front(id, true, &mut late).is_none());
    assert!(late.is_none() && waits.is_some());
    assert!(input.claim_front(id, false, &mut waits).is_some());
}

/// A front request withdrawn after part of it went out, before the
/// withdrawing call's next look.
fn withdrawn_after_part(input: &mut InputQueue, who: &Owner) -> (RequestId, Option<Seat>) {
    let (id, mut runs) = waiting(input, who);
    assert!(input.claim_front(id, false, &mut runs).is_some());
    let withdraws = input.attach(id);
    assert_eq!(input.withdraw(who, id), Ok(true));
    input.finish_front(id, Some("2 of 5 keys".into()), Some(true));
    input.read_front(id, &mut runs);
    (id, withdraws)
}

#[test]
fn a_newer_action_leaves_a_withdrawals_receipt_to_the_call_that_waits_for_it() {
    let (mut input, a) = one();
    let (id, mut withdraws) = withdrawn_after_part(&mut input, &a);
    submit_front(&mut input, &a, "key y", "Keys in Dia", key_x());
    input.replace_fronts(&a);
    assert!(!input.wait_look(Some(id), true, &mut withdraws, false, false));
    assert_eq!(
        stopped_and_sent(&input, &a, id),
        ("stopped".into(), Some(true))
    );
    // Read, it goes with the next action.
    input.replace_fronts(&a);
    assert!(input.queue.request(id).is_none());
}

#[test]
fn a_session_done_leaves_what_a_call_still_waits_to_read() {
    let (mut input, a) = one();
    let (id, mut withdraws) = withdrawn_after_part(&mut input, &a);
    input.done(&a);
    assert!(!input.wait_look(Some(id), true, &mut withdraws, false, false));
    assert_eq!(
        stopped_and_sent(&input, &a, id),
        ("stopped".into(), Some(true))
    );
    input.done(&a);
    assert!(input.queue.request(id).is_none());

    // One that ran, too.
    let (id, mut runs) = waiting(&mut input, &a);
    let mut waits = input.attach(id);
    assert!(input.claim_front(id, false, &mut runs).is_some());
    input.finish_front(id, None, Some(true));
    input.keep_outcome(id, Ok(serde_json::Map::new()));
    input.read_front(id, &mut runs);
    input.done(&a);
    assert_eq!(
        input.read_front(id, &mut waits),
        Some(Ok(serde_json::Map::new()))
    );
    assert!(input.queue.request(id).is_none());
}

#[test]
fn a_read_receipt_of_an_ended_display_goes_with_the_next_cleanup() {
    let (mut input, a, b) = two();
    let (id, mut withdraws) = withdrawn_after_part(&mut input, &a);
    input.end_display(1);
    assert!(input.queue.request(id).is_some());
    input.read_front(id, &mut withdraws);
    input.replace_fronts(&b);
    submit_front(&mut input, &b, "key x", "Keys in Dia", key_x());
    assert!(input.queue.request(id).is_none());
}
