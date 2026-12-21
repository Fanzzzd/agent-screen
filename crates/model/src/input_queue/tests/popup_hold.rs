use super::*;
use crate::popup_hold::{Next, POPUP_HOLD_CAP_MS, POPUP_HOLD_MAX_MS};

#[test]
fn a_pop_up_holds_a_mode_opened_grant_after_its_click() {
    let cap = 100 + POPUP_HOLD_CAP_MS;
    let (mut q, click) = clicking(Mode::Auto);
    assert!(q.hold_popup(click, 77, cap));
    assert!(q.finish(click, 100));
    // The click's own done, as every real click sends, ends nothing.
    q.done(&owner("a", 1), 100);
    assert!(q.grant().is_some());
    assert_eq!(q.pending_end(), None);
    let hold = q.popup_hold().unwrap();
    assert_eq!((hold.request, hold.window), (click, 77));
    assert_eq!(hold.owner, owner("a", 1));
    // Ticks leave it, until the cap.
    assert!(!q.tick(5_000));
    assert!(!q.tick(cap - 1));
    assert!(q.tick(cap));
    assert!(q.grant().is_none());
    let end = q.pending_end().unwrap();
    assert!(end.restore && end.armed);
    assert_eq!(end.opened, Opened::Mode(Mode::Auto));
}

#[test]
fn without_a_pop_up_the_grant_ends_with_the_click_as_before() {
    let (mut q, click) = clicking(Mode::Auto);
    assert!(q.finish(click, 100));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}

#[test]
fn the_next_input_or_the_closed_pop_up_releases_the_hold() {
    let (mut q, click) = clicking(Mode::Yolo);
    assert!(q.hold_popup(click, 77, 20_100));
    assert!(q.finish(click, 100));
    // Another hold's release, as a stale one: nothing.
    assert!(!q.release_popup(click + 1, 200));
    assert!(q.grant().is_some());
    assert!(q.release_popup(click, 300));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    // Once released, a second release finds nothing.
    assert!(!q.release_popup(click, 400));
}

#[test]
fn the_next_real_click_takes_the_hold_over() {
    let (mut q, click) = clicking(Mode::Auto);
    assert!(q.hold_popup(click, 77, 20_100));
    assert!(q.finish(click, 100));
    // The session's next real click runs in the same grant, with no
    // new approval and no restore in between.
    let more = add(&mut q, "a", 1, "click-more", 200);
    assert_eq!(q.start(200), Some(more));
    // The hold stays through it, until what it did is known.
    let hold = q.popup_hold().unwrap();
    assert_eq!((hold.request, hold.next), (click, Some(more)));
    assert_eq!(q.pending_end(), None);
    // The card closed as the click landed on its button: the hold is
    // over, and the grant goes on only until the click is.
    assert!(q.release_popup(click, 250));
    assert_eq!(q.popup_hold(), None);
    assert!(q.grant().is_some());
    // It opened the menu: held again, from now.
    assert!(q.hold_popup(more, 78, 20_300));
    assert!(q.finish(more, 300));
    assert!(q.grant().is_some());
    let hold = q.popup_hold().unwrap();
    assert_eq!((hold.request, hold.window, hold.next), (more, 78, None));
    // The first click's release, arriving late, ends nothing.
    assert!(!q.release_popup(click, 350));
    assert!(q.popup_hold().is_some());
    // It opened nothing: the grant ends with it.
    let last = add(&mut q, "a", 1, "click-item", 400);
    assert_eq!(q.start(400), Some(last));
    assert!(q.finish(last, 500));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}

#[test]
fn the_users_touch_and_stop_end_a_held_grant() {
    let (mut q, click) = clicking(Mode::Auto);
    assert!(q.hold_popup(click, 77, 20_100));
    assert!(q.finish(click, 100));
    q.user_input();
    assert!(q.grant().is_none());
    // The mode's grant restores: the user never gave the front up.
    assert!(q.pending_end().unwrap().restore);

    let (mut q, click) = clicking(Mode::Yolo);
    assert!(q.hold_popup(click, 77, 20_100));
    assert!(q.finish(click, 100));
    q.stop();
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}

#[test]
fn only_a_running_click_in_a_mode_opened_grant_holds() {
    // A grant the user opened stays for its idle time anyway.
    let mut q = queue();
    let click = add(&mut q, "a", 1, "click", 0);
    assert!(q.allow(q.approval(), 0));
    assert_eq!(q.start(0), Some(click));
    assert!(!q.hold_popup(click, 77, 20_000));
    assert_eq!(q.popup_hold(), None);

    // Not the running request.
    let (mut q, click) = clicking(Mode::Auto);
    assert!(!q.hold_popup(click + 1, 77, 20_000));
    // The user touched during the click: the grant is gone.
    q.user_input();
    assert!(!q.hold_popup(click, 77, 20_000));
    assert!(q.finish(click, 100));
    assert!(q.grant().is_none());

    // After the loan is over it is too late.
    let (mut q, click) = clicking(Mode::Auto);
    assert!(q.finish(click, 100));
    assert!(!q.hold_popup(click, 77, 20_000));
}

#[test]
fn a_takeover_a_closed_display_and_a_disconnect_end_the_hold() {
    let held = || {
        let (mut q, click) = clicking(Mode::Auto);
        assert!(q.hold_popup(click, 77, 20_100));
        assert!(q.finish(click, 100));
        assert!(q.grant().is_some());
        q
    };
    let mut q = held();
    q.takeover(1, true, 200);
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    // Another display's Takeover leaves it.
    let mut q = held();
    q.takeover(2, true, 200);
    assert!(q.popup_hold().is_some());

    let mut q = held();
    q.end_display(1, 200);
    assert!(q.grant().is_none());
    let mut q = held();
    q.end_display(2, 200);
    assert!(q.popup_hold().is_some());

    let mut q = held();
    q.disconnect(owner("a", 1).connection, 200);
    assert!(q.grant().is_none());
}

#[test]
fn another_sessions_loan_waits_for_the_hold_to_end() {
    let (mut q, click) = held();
    let drag = add(&mut q, "b", 2, "drag", 200);
    // Not in this grant: it would bring another app forward and close
    // the pop-up.
    assert!(!q.ready());
    assert_eq!(q.start(200), None);
    assert_eq!(q.popup_hold().map(|hold| hold.request), Some(click));
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    // The next input ran: the grant ends and restores first.
    assert!(q.release_popup(click, 300));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.start(300), None);
    // Then the mode opens a new grant for what waited.
    restored(&mut q);
    assert!(q.open_by_mode(Mode::Auto, 400));
    assert_eq!(q.start(400), Some(drag));
}

#[test]
fn the_same_sessions_other_display_waits_too() {
    let (mut q, _) = held();
    assert_eq!(
        q.register("a".into(), owner("a", 4).connection, 4),
        Some(owner("a", 4))
    );
    let other = add(&mut q, "a", 4, "click", 200);
    assert_eq!(q.start(200), None);
    assert!(q.popup_hold().is_some());
    assert_eq!(q.request(other).unwrap().status, Status::Queued);
}

#[test]
fn the_hold_ends_at_its_cap_whatever_waits() {
    let cap = 100 + POPUP_HOLD_CAP_MS;
    let (mut q, _) = held();
    let drag = add(&mut q, "b", 2, "drag", 200);
    assert!(!q.tick(cap - 1));
    assert!(q.grant().is_some());
    // Work waits, so the grant is not idle: the cap ends it all the same.
    assert!(q.tick(cap));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    // Nothing starts before the front is back.
    assert_eq!(q.start(cap), None);
    restored(&mut q);
    assert!(q.open_by_mode(Mode::Auto, cap + 100));
    assert_eq!(q.start(cap + 100), Some(drag));
}

#[test]
fn a_start_at_the_cap_ends_the_grant_rather_than_running_another_loan() {
    let cap = 100 + POPUP_HOLD_CAP_MS;
    let (mut q, _) = held();
    let drag = add(&mut q, "b", 2, "drag", 200);
    // The first look after the cap is the one for the next loan.
    assert_eq!(q.start(cap), None);
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
}

#[test]
fn the_holding_sessions_next_loan_runs_before_another_sessions() {
    let (mut q, _) = held();
    // Asked first, by another session.
    let drag = add(&mut q, "b", 2, "drag", 200);
    let more = add(&mut q, "a", 1, "click-more", 300);
    assert!(q.ready());
    assert_eq!(q.start(300), Some(more));
    assert!(q.popup_hold().is_some());
    // It ran and opened nothing: the hold is over, and the grant ends
    // with it. The other session's loan never runs in this grant: the
    // user's front app comes back first.
    assert!(q.finish(more, 400));
    assert_eq!(q.popup_hold(), None);
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.start(400), None);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    restored(&mut q);
    assert!(q.open_by_mode(Mode::Auto, 500));
    assert_eq!(q.start(500), Some(drag));
}

#[test]
fn a_next_loan_that_sent_nothing_leaves_the_hold_on() {
    let (mut q, click) = held();
    let drag = add(&mut q, "b", 2, "drag", 200);
    let more = add(&mut q, "a", 1, "click-more", 300);
    assert_eq!(q.start(300), Some(more));
    // Refused before its press, as when what is under the point
    // changed: it chose nothing, and the pop-up is still open.
    q.fail(more);
    assert!(q.finish_unsent(more, 400));
    assert_eq!(
        q.request(more).unwrap().status,
        Status::Stopped(Stop::Failed)
    );
    let hold = q.popup_hold().unwrap();
    assert_eq!((hold.request, hold.window, hold.next), (click, 77, None));
    assert!(q.grant().is_some());
    assert_eq!(q.pending_end(), None);
    // Still held: the other session's loan waits on.
    assert_eq!(q.start(400), None);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    // The same click again, once its call has read the refusal, runs
    // under the same hold, and ends it.
    assert!(q.forget(more));
    let again = add(&mut q, "a", 1, "click-more", 500);
    assert_eq!(q.start(500), Some(again));
    assert!(q.finish(again, 600));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.start(600), None);
}

#[test]
fn a_hold_left_on_by_an_unsent_loan_still_ends_at_its_cap_and_when_released() {
    let unsent = || {
        let (mut q, click) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        let more = add(&mut q, "a", 1, "click-more", 300);
        assert_eq!(q.start(300), Some(more));
        q.fail(more);
        assert!(q.finish_unsent(more, 400));
        (q, click, drag)
    };
    let cap = 100 + POPUP_HOLD_CAP_MS;
    let (mut q, _, drag) = unsent();
    assert!(!q.tick(cap - 1));
    assert!(q.tick(cap));
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    // The pop-up closed.
    let (mut q, click, _) = unsent();
    assert!(q.release_popup(click, 500));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    // The user's touch.
    let (mut q, _, _) = unsent();
    q.user_input();
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}

#[test]
fn a_hold_that_ends_while_a_loan_runs_ends_the_grant_before_another_sessions_loan() {
    // Each time session b's drag waits, and must not run in this grant.
    let after = |q: &mut Queue, drag: RequestId| {
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore);
        assert_eq!(q.request(drag).unwrap().status, Status::Queued);
        assert_eq!(q.start(1_000), None);
    };
    // The pop-up closed while the click that opened it still ran.
    let (mut q, click) = clicking(Mode::Auto);
    let drag = add(&mut q, "b", 2, "drag", 10);
    assert!(q.hold_popup(click, 77, 20_100));
    assert!(q.release_popup(click, 50));
    assert!(q.grant().is_some());
    assert!(!q.ready());
    assert!(q.finish(click, 100));
    after(&mut q, drag);

    // The pop-up closed while the session's next loan ran, which
    // opened none of its own.
    let (mut q, click) = held();
    let drag = add(&mut q, "b", 2, "drag", 200);
    let more = add(&mut q, "a", 1, "click-more", 300);
    assert_eq!(q.start(300), Some(more));
    assert!(q.release_popup(click, 350));
    // A second release finds no hold.
    assert!(!q.release_popup(click, 360));
    assert!(q.finish(more, 400));
    after(&mut q, drag);

    // The same, and the loan was refused: the hold was over already.
    let (mut q, click) = held();
    let drag = add(&mut q, "b", 2, "drag", 200);
    let more = add(&mut q, "a", 1, "click-more", 300);
    assert_eq!(q.start(300), Some(more));
    assert!(q.release_popup(click, 350));
    q.fail(more);
    assert!(q.finish_unsent(more, 400));
    after(&mut q, drag);

    // A Takeover of the held display while its next loan runs.
    let (mut q, _) = held();
    let drag = add(&mut q, "b", 2, "drag", 200);
    let more = add(&mut q, "a", 1, "click-more", 300);
    assert_eq!(q.start(300), Some(more));
    q.takeover(1, true, 350);
    assert_eq!(q.popup_hold(), None);
    assert!(q.grant().is_some());
    // No new hold for a click the Takeover stopped.
    assert!(!q.hold_popup(more, 78, 20_400));
    assert!(q.finish(more, 400));
    after(&mut q, drag);

    // Its display ended while the click that opened the pop-up ran.
    let (mut q, click) = clicking(Mode::Auto);
    let drag = add(&mut q, "b", 2, "drag", 10);
    assert!(q.hold_popup(click, 77, 20_100));
    q.end_display(1, 50);
    assert!(q.finish(click, 100));
    after(&mut q, drag);
}

#[test]
fn an_input_that_took_no_loan_ends_the_hold_only_if_it_sent_something() {
    let (mut q, click) = held();
    let drag = add(&mut q, "b", 2, "drag", 200);
    // Refused, as a click aimed at a pop-up that moved: the hold stays.
    assert!(!q.next_input(click, Next::Other, Input::Nothing, true, 300));
    assert_eq!(q.popup_hold().map(|hold| hold.request), Some(click));
    assert_eq!(q.start(300), None);
    // Another hold's input, as a stale one: nothing.
    assert!(!q.next_input(click + 1, Next::Other, Input::Sent, true, 350));
    assert!(q.popup_hold().is_some());
    // It ran: the grant ends, and restores before the drag.
    assert!(q.next_input(click, Next::Other, Input::Sent, true, 400));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.start(400), None);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
}

#[test]
fn typing_into_a_search_box_keeps_the_hold_until_a_result_is_chosen() {
    // The real click opened the search box's pop-up at 100.
    let (mut q, click) = held();
    // Another session waits: nothing of it runs while the agent types.
    let drag = add(&mut q, "b", 2, "drag", 150);
    // Select All, then the query: the app stays in front, so its
    // results can show.
    assert!(!q.next_input(click, Next::Typing, Input::Sent, true, 200));
    assert!(!q.next_input(click, Next::Typing, Input::Sent, false, 300));
    assert_eq!(q.popup_hold().map(|hold| hold.request), Some(click));
    assert_eq!(q.start(300), None);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    let renewed = (300 + POPUP_HOLD_CAP_MS).min(100 + POPUP_HOLD_MAX_MS);
    assert_eq!(q.popup_hold().unwrap().until_ms, renewed);
    assert!(!q.tick(renewed - 1));
    assert!(q.popup_hold().is_some());
    // Down to a result, with its results still open: the hold stays.
    assert!(!q.next_input(click, Next::MovesOn, Input::Sent, true, 400));
    assert!(q.popup_hold().is_some());
    // Return chose it and the results closed: the grant ends and
    // restores before the other session's drag.
    assert!(q.next_input(click, Next::MovesOn, Input::Sent, false, 500));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.start(500), None);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
}

#[test]
fn a_click_after_typing_ends_the_hold() {
    let (mut q, click) = held();
    assert!(!q.next_input(click, Next::Typing, Input::Sent, true, 200));
    // The choice in the results.
    assert!(q.next_input(click, Next::Other, Input::Sent, true, 300));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}

#[test]
fn typing_never_holds_past_the_absolute_bound() {
    let (mut q, click) = held();
    // The click began the hold at 100; typing repeatedly never stretches past the bound.
    let step = (POPUP_HOLD_CAP_MS / 2).max(1);
    let mut now = 100;
    while now + step < 100 + POPUP_HOLD_MAX_MS {
        now += step;
        assert!(!q.next_input(click, Next::Typing, Input::Sent, true, now));
        assert!(!q.tick(now));
    }
    assert_eq!(q.popup_hold().unwrap().until_ms, 100 + POPUP_HOLD_MAX_MS);
    assert!(!q.tick(100 + POPUP_HOLD_MAX_MS - 1));
    assert!(q.tick(100 + POPUP_HOLD_MAX_MS));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}

#[test]
fn the_users_touch_still_ends_a_hold_the_agent_typed_into() {
    let (mut q, click) = held();
    assert!(!q.next_input(click, Next::Typing, Input::Sent, true, 200));
    q.user_input();
    assert!(q.grant().is_none());
    assert_eq!(q.popup_hold(), None);
}

#[test]
fn after_typing_the_hold_follows_the_apps_new_results_pop_up() {
    let (mut q, click) = held();
    // Nothing typed yet: the pop-up closed, and the hold ends, even with
    // another pop-up of the app open.
    let (mut untyped, first) = held();
    assert!(untyped.popup_gone(first, Some(78), 200));
    assert!(untyped.grant().is_none());
    // The query redrew the results in window 78.
    assert!(!q.next_input(click, Next::Typing, Input::Sent, true, 200));
    assert!(!q.popup_gone(click, Some(78), 300));
    assert_eq!(q.popup_hold().map(|hold| hold.window), Some(78));
    // A stale hold's look: nothing.
    assert!(!q.popup_gone(click + 1, None, 350));
    assert!(q.popup_hold().is_some());
    // No pop-up of the app left: the hold ends.
    assert!(q.popup_gone(click, None, 400));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}

#[test]
fn a_hold_its_display_or_session_ends_takes_the_grant_with_it() {
    // Another session waits each time: it gets a new grant, after the
    // front is back.
    let waiting = || {
        let (mut q, _) = held();
        let drag = add(&mut q, "b", 2, "drag", 200);
        (q, drag)
    };
    let (mut q, drag) = waiting();
    q.takeover(1, true, 300);
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
    assert_eq!(q.start(300), None);
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);

    let (mut q, _) = waiting();
    q.end_display(1, 300);
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);

    let (mut q, _) = waiting();
    q.disconnect(owner("a", 1).connection, 300);
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}

#[test]
fn allow_makes_a_held_grant_the_users_and_ends_the_hold() {
    let (mut q, click) = held();
    let bank = protected(&mut q, "b", 2, 200);
    assert!(q.allow(q.approval(), 300));
    assert_eq!(q.popup_hold(), None);
    assert!(!q.release_popup(click, 350));
    // The user's grant runs what it admits.
    assert_eq!(q.start(400), Some(bank));
}

#[test]
fn a_release_while_the_click_still_runs_ends_the_grant_with_the_click() {
    let (mut q, click) = clicking(Mode::Auto);
    assert!(q.hold_popup(click, 77, 20_100));
    assert!(q.release_popup(click, 50));
    assert!(q.grant().is_some());
    assert_eq!(q.pending_end(), None);
    assert!(q.finish(click, 100));
    assert!(q.grant().is_none());
    assert!(q.pending_end().unwrap().restore);
}
