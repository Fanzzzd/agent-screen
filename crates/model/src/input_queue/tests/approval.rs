use super::*;

#[test]
fn a_mode_opened_grant_admits_no_ask_only_request() {
    let mut q = queue();
    let bank = protected(&mut q, "a", 1, 0);
    // Only an ask_only request waits: the mode opens nothing.
    assert!(!q.open_by_mode(Mode::Auto, 0));
    let drag = add(&mut q, "b", 2, "drag", 0);
    assert!(q.open_by_mode(Mode::Auto, 1));
    assert_eq!(q.mode_grant(), Some(Mode::Auto));
    assert_eq!(q.request(drag).unwrap().times.allowed, Some(1));
    assert_eq!(q.request(bank).unwrap().times.allowed, None);
    assert!(!q.grant_covers(q.request(bank).unwrap()));
    assert_eq!(q.start(1), Some(drag));
    assert!(q.finish(drag, 2));
    // The bank click never ran in it, and kept no grant open.
    assert!(q.grant().is_none());
    assert_eq!(q.request(bank).unwrap().status, Status::Queued);
    // Ask never opens one.
    restored(&mut q);
    add(&mut q, "c", 3, "drag", 3);
    assert!(!q.open_by_mode(Mode::Ask, 3));
}

#[test]
fn an_ask_only_request_arriving_in_a_mode_grant_is_not_admitted() {
    let mut q = queue();
    let drag = add(&mut q, "a", 1, "drag", 0);
    assert!(q.open_by_mode(Mode::Yolo, 0));
    let bank = protected(&mut q, "b", 2, 1);
    assert_eq!(q.request(bank).unwrap().times.allowed, None);
    assert!(!q.grant_covers(q.request(bank).unwrap()));
    assert_eq!(q.start(1), Some(drag));
    assert!(q.finish(drag, 2));
    assert_eq!(q.start(2), None);
    assert_eq!(q.request(bank).unwrap().status, Status::Queued);
}

#[test]
fn only_an_allow_given_while_it_waits_covers_an_each_request() {
    // The mode never runs it.
    let mut q = queue();
    let drag = add(&mut q, "a", 1, "drag", 0);
    let prompt = prompt_click(&mut q, "b", 2, 0);
    assert!(q.open_by_mode(Mode::Yolo, 0));
    assert_eq!(q.start(0), Some(drag));
    assert!(q.finish(drag, 1));
    assert_eq!(q.start(1), None);
    assert!(!q.request(prompt).unwrap().approved);
    restored(&mut q);
    // The user's Allow on its card covers it, and says so.
    let plain = add(&mut q, "a", 1, "drag2", 2);
    assert!(q.allow(q.approval(), 2));
    assert!(q.request(prompt).unwrap().approved);
    assert_eq!(q.start(2), Some(prompt));
    // A later one arriving in the user's open grant is not covered by
    // it: it waits for its own Allow once that grant ends.
    let again = prompt_click(&mut q, "c", 3, 3);
    assert_eq!(q.request(again).unwrap().times.allowed, None);
    assert!(!q.grant_covers(q.request(again).unwrap()));
    assert!(q.grant_covers(q.request(plain).unwrap()));
    assert!(q.finish(prompt, 4));
    assert_eq!(q.start(4), Some(plain));
    assert!(q.finish(plain, 5));
    assert!(q.grant().is_none() || q.start(5).is_none());
    assert!(!q.request(again).unwrap().approved);
    q.tick(6 + IDLE_MS);
    if q.pending_end().is_some() {
        restored(&mut q);
    }
    assert!(q.grant().is_none());
    assert!(q.allow(q.approval(), 7 + IDLE_MS));
    assert!(q.request(again).unwrap().approved);
    assert_eq!(q.start(7 + IDLE_MS), Some(again));
}

#[test]
fn allow_upgrades_a_mode_opened_grant() {
    let mut q = queue();
    let drag = add(&mut q, "a", 1, "drag", 0);
    let bank = protected(&mut q, "b", 2, 0);
    assert!(q.open_by_mode(Mode::Auto, 0));
    let card = q.approval();
    assert!(q.allow(card, 5));
    assert_eq!(q.mode_grant(), None);
    assert_eq!(q.grant().unwrap().opened, Opened::User);
    assert!(q.grant().unwrap().admits(&owner("b", 2)));
    assert_eq!(q.request(bank).unwrap().times.allowed, Some(5));
    assert_eq!(q.start(5), Some(drag));
    assert!(q.finish(drag, 6));
    assert_eq!(q.start(6), Some(bank));
    // A stale card can't approve twice.
    assert!(!q.allow(card, 7));
}

#[test]
fn an_allowed_mode_grant_still_ends_its_armed_hold() {
    let mut q = queue();
    let drag = add(&mut q, "a", 1, "drag", 0);
    let _bank = protected(&mut q, "b", 2, 0);
    assert!(q.open_by_mode(Mode::Yolo, 0));
    assert!(q.allow(q.approval(), 1));
    assert!(q.grant().unwrap().armed);
    assert_eq!(q.start(1), Some(drag));
    assert!(q.finish(drag, 2));
    q.stop();
    let end = q.pending_end().expect("the grant ends");
    assert_eq!(end.opened, Opened::User);
    assert!(end.armed);
}

#[test]
fn not_now_beside_a_mode_grant_declines_only_what_it_asked_for() {
    let mut q = queue();
    let drag = add(&mut q, "a", 1, "drag", 0);
    let bank = protected(&mut q, "b", 2, 0);
    assert!(q.open_by_mode(Mode::Auto, 0));
    q.decline(q.approval(), 1);
    assert_eq!(q.request(bank).unwrap().status, Status::Declined);
    assert_eq!(q.request(bank).unwrap().sent, Some(false));
    assert_eq!(q.request(drag).unwrap().status, Status::Queued);
    assert_eq!(q.request(drag).unwrap().sent, None);
    assert_eq!(q.mode_grant(), Some(Mode::Auto));
}

#[test]
fn a_mode_opened_grant_ends_with_the_queue_empty() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    assert!(q.open_by_mode(Mode::Auto, 0));
    assert_eq!(q.start(0), Some(a));
    assert!(q.grant().is_some());
    assert!(q.finish(a, 100));
    // No 30 s grace: it ends now, and restores.
    assert!(q.grant().is_none());
    let end = q.pending_end().unwrap();
    assert!(end.restore);
    assert_eq!(end.opened, Opened::Mode(Mode::Auto));
    // A detached request does not keep it open either.
    restored(&mut q);
    let b = add(&mut q, "b", 2, "drag", 200);
    assert!(q.open_by_mode(Mode::Yolo, 200));
    leave(&mut q, b, 201);
    q.tick(201);
    assert!(q.grant().is_none());
}

#[test]
fn a_stop_or_an_auto_touch_restores_and_an_ask_touch_does_not() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    assert!(q.open_by_mode(Mode::Auto, 0));
    assert_eq!(q.start(0), Some(a));
    q.user_input();
    assert_eq!(q.request(a).unwrap().status, Status::Stopping(Stop::User));
    assert!(q.pending_end().unwrap().restore);
    assert!(q.finish(a, 1));
    restored(&mut q);

    let b = add(&mut q, "b", 2, "drag", 2);
    assert!(q.allow(q.approval(), 2));
    assert_eq!(q.start(2), Some(b));
    q.user_input();
    assert!(!q.pending_end().unwrap().restore);
    assert!(q.finish(b, 3));
    restored(&mut q);

    // The Red Glow lost its screens, as when the lid opens: nobody took over
    // yet. A touch before the cleanup still does.
    let c = add(&mut q, "c", 3, "drag", 4);
    assert!(q.allow(q.approval(), 4));
    assert_eq!(q.start(4), Some(c));
    q.stop();
    assert!(q.pending_end().unwrap().restore);
    q.user_input();
    assert!(!q.pending_end().unwrap().restore);
}

#[test]
fn a_grant_that_ends_before_any_loan_restores_nothing() {
    // The mode opened a grant, and its Red Glow didn't show: revoked
    // before a loan ran, nothing moved the pointer or front app (#342).
    for end in [Queue::user_input as fn(&mut Queue), Queue::stop] {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        assert!(q.open_by_mode(Mode::Auto, 0));
        end(&mut q);
        let ended = q.pending_end().unwrap();
        assert!(!ended.restore && !ended.loaned && ended.armed);
        restored(&mut q);
        // The request waits for the next grant.
        assert_eq!(q.request(a).unwrap().status, Status::Queued);
    }
}

#[test]
fn stop_ends_each_kind_and_restores() {
    for mode in [None, Some(Mode::Auto), Some(Mode::Yolo)] {
        let mut q = queue();
        let a = add(&mut q, "a", 1, "drag", 0);
        match mode {
            Some(mode) => assert!(q.open_by_mode(mode, 0)),
            None => assert!(q.allow(q.approval(), 0)),
        }
        assert_eq!(q.start(0), Some(a));
        q.stop();
        assert!(q.grant().is_none());
        assert!(q.pending_end().unwrap().restore, "{mode:?}");
        assert_eq!(q.request(a).unwrap().status, Status::Stopping(Stop::User));
        assert!(q.finish(a, 1));
        restored(&mut q);
        // The next one is not opened by the stop.
        add(&mut q, "b", 2, "drag", 2);
        assert!(q.grant().is_none());
    }
}

#[test]
fn a_takeover_still_stops_the_loan_in_a_mode_opened_grant() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    assert!(q.open_by_mode(Mode::Yolo, 0));
    assert_eq!(q.start(0), Some(a));
    q.takeover(1, true, 1);
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopping(Stop::Takeover)
    );
    assert!(!q.may_send(a, &owner("a", 1)));
    // A request on a display in a Takeover never opens one.
    assert!(q.finish(a, 2));
    restored(&mut q);
    add(&mut q, "a", 1, "drag2", 3);
    assert!(!q.open_by_mode(Mode::Yolo, 3));
}

#[test]
fn the_limits_hold_in_a_mode_opened_grant() {
    let mut q = queue();
    add(&mut q, "a", 1, "op-0", 0);
    assert!(q.open_by_mode(Mode::Yolo, 0));
    // One session's share; replacing keeps one queued, so the records
    // that count are kept results.
    let a = owner("a", 1);
    let refused = (1..MAX_SESSION_REQUESTS * 2)
        .map(|n| q.enqueue(a.clone(), format!("op-{n}"), "Drag".into(), 0))
        .find_map(Result::err);
    assert_eq!(refused, Some(EnqueueError::SessionFull));
    let held = q
        .requests()
        .filter(|r| r.owner.connection == a.connection)
        .count();
    assert_eq!(held, MAX_SESSION_REQUESTS);
    assert!(q.requests().count() <= MAX_REQUESTS);
}

#[test]
fn retrying_with_a_protected_or_each_request_upgrades_flags_and_clears_allowance() {
    let mut q = queue();
    let a = owner("a", 1);
    let id = q
        .enqueue(a.clone(), "drag".into(), "Wait for mouse".into(), 0)
        .unwrap();
    leave(&mut q, id, 0);
    let card = q.approval();
    assert!(!q.request(id).unwrap().ask_only);
    assert!(!q.request(id).unwrap().each);

    // User approves the unprotected request, then the grant idles out
    // leaving it queued with `approved = true`.
    assert!(q.allow(card, 1));
    assert!(q.request(id).unwrap().approved);
    assert!(!q.tick(1));
    assert!(q.tick(1 + IDLE_MS));
    restored(&mut q);

    // Retrying the same operation with a protected `each` request must
    // upgrade `ask_only` + `each`, revoke the earlier approval/allowance,
    // bump the approval token, and refresh the shown reason.
    let before_upgrade_card = q.approval();
    let retry = q
        .enqueue_each(a, "drag".into(), "Drag into Keychain".into(), 50_000)
        .unwrap();
    assert_eq!(retry, id);
    let r = q.request(id).unwrap();
    assert!(r.ask_only);
    assert!(r.each);
    assert!(!r.approved);
    assert_eq!(r.times.allowed, None);
    assert_eq!(r.reason, "Drag into Keychain");
    assert_ne!(q.approval(), before_upgrade_card);
    assert!(!q.open_by_mode(Mode::Auto, 50_001));
    assert!(!q.open_by_mode(Mode::Yolo, 50_002));
}

#[test]
fn a_protected_each_request_does_not_piggyback_on_an_open_user_grant() {
    let mut q = queue();
    let a = owner("a", 1);
    let b = owner("b", 2);
    let plain = q.enqueue(a, "drag-a".into(), "Drag A".into(), 0).unwrap();
    assert!(q.allow(q.approval(), 1));
    assert_eq!(q.start(1), Some(plain));
    assert!(q.finish(plain, 2));

    // While the user's grant is still open, a protected `each` request
    // must not be admitted or started without its own Allow.
    let bank = q
        .enqueue_each(b, "drag-b".into(), "Drag into Bank".into(), 3)
        .unwrap();
    assert!(!q.grant_covers(q.request(bank).unwrap()));
    assert_eq!(q.start(3), None);
    assert!(!q.request(bank).unwrap().approved);

    // Once the user grant ends, a fresh Allow admits and runs it.
    assert!(q.tick(3 + IDLE_MS));
    restored(&mut q);
    assert!(q.allow(q.approval(), 40_000));
    assert!(q.request(bank).unwrap().approved);
    assert_eq!(q.start(40_000), Some(bank));
}

#[test]
fn inserting_or_replacing_protected_request_invalidates_stale_approval_token() {
    let mut q = queue();
    let a = owner("a", 1);
    let b = owner("b", 2);
    let _plain = q.enqueue(a, "drag-a".into(), "Drag A".into(), 0).unwrap();
    let stale_card = q.approval();

    // A Protected App request arrives while the UI is awaiting `save()`:
    // `stale_card` MUST be rejected instead of silently approving `bank`.
    let bank = q
        .enqueue_each(b.clone(), "drag-b".into(), "Drag into Bank".into(), 1)
        .unwrap();
    assert_ne!(q.approval(), stale_card);
    assert!(!q.allow(stale_card, 2));
    assert!(!q.request(bank).unwrap().approved);

    // Replacing a waiting Protected App request with a new one also bumps
    // the approval token so the previous card cannot approve the replacement.
    let card_for_bank = q.approval();
    let bank2 = q
        .enqueue_each(b, "drag-b2".into(), "Different drag into Bank".into(), 3)
        .unwrap();
    assert_ne!(q.approval(), card_for_bank);
    assert!(!q.allow(card_for_bank, 4));
    assert!(!q.request(bank2).unwrap().approved);
}

#[test]
fn allow_hands_approves_plain_wait_without_approving_protected_request() {
    let mut q = queue();
    let a = owner("a", 1);
    let b = owner("b", 2);
    let plain = q.enqueue(a, "drag-a".into(), "Drag A".into(), 0).unwrap();
    let bank = q
        .enqueue_each(b, "drag-b".into(), "Drag into Bank".into(), 1)
        .unwrap();

    let approval = q.approval();
    assert!(q.allow_hands(1, approval, 2));
    assert!(q.request(plain).unwrap().approved);
    assert!(!q.request(bank).unwrap().approved);
    assert!(q.grant_covers(q.request(plain).unwrap()));
    assert!(!q.grant_covers(q.request(bank).unwrap()));
    assert_eq!(q.start(2), Some(plain));
    assert!(q.finish(plain, 3));
    assert_eq!(q.start(3), None);
}

#[test]
fn allow_hands_on_display_1_never_starts_older_display_2_or_lapsed_protected_request() {
    let mut q = queue();
    let a = owner("a", 1);
    let b = owner("b", 2);
    // Display 2 has an older Protected App request whose earlier grant
    // expired while detached (leaving `approved = true`).
    let old_bank = q
        .enqueue_each(b.clone(), "bank".into(), "Bank click".into(), 0)
        .unwrap();
    leave(&mut q, old_bank, 0);
    assert!(q.allow(q.approval(), 1));
    assert!(q.request(old_bank).unwrap().approved);
    assert!(!q.tick(1));
    assert!(q.tick(1 + IDLE_MS));
    restored(&mut q);
    q.attach(old_bank, 2 + IDLE_MS);

    // Display 1 submits a newer plain request and the user clicks
    // "Let the agent continue" on display 1.
    let plain = q
        .enqueue(a, "drag-a".into(), "Drag A".into(), 3 + IDLE_MS)
        .unwrap();
    let approval = q.approval();
    assert!(q.allow_hands(1, approval, 4 + IDLE_MS));
    // A brand-new plain request submitted on display 2 while display 1's
    // scoped hands grant is open must NOT enter `participants` or get
    // `allowedAt`.
    let new_d2 = q
        .enqueue(b, "drag-b".into(), "Drag B".into(), 4 + IDLE_MS)
        .unwrap();
    assert_eq!(q.request(new_d2).unwrap().times.allowed, None);
    assert!(!q.grant_covers(q.request(new_d2).unwrap()));
    assert!(!q.grant_covers(q.request(old_bank).unwrap()));
    assert_eq!(
        q.start(4 + IDLE_MS),
        Some(plain),
        "scoped allow_hands(1) must start display 1, never display 2's older request"
    );
    assert!(q.finish(plain, 5 + IDLE_MS));
    assert_eq!(q.start(5 + IDLE_MS), None);
    assert_eq!(q.request(new_d2).unwrap().times.allowed, None);
}

#[test]
fn mode_grant_allow_only_approves_ask_only_requests_shown_on_card() {
    let mut q = queue();
    let drag = add(&mut q, "a", 1, "drag", 0);
    let bank = protected(&mut q, "b", 2, 0);
    // A detached plain request on display 3 is NOT admitted by `open_by_mode`
    // and NOT shown on the mode-grant card (which lists only `ask_only`).
    let hidden = add(&mut q, "c", 3, "hidden", 0);
    leave(&mut q, hidden, 0);
    assert!(q.open_by_mode(Mode::Auto, 0));

    let card = q.approval();
    assert!(q.allow(card, 2));
    assert!(q.request(bank).unwrap().approved);
    assert!(!q.request(hidden).unwrap().approved);
    assert_eq!(q.request(hidden).unwrap().times.allowed, None);
    assert_eq!(q.start(2), Some(drag));
}

#[test]
fn withdrawing_last_protected_request_during_mode_grant_invalidates_delayed_allow() {
    let (mut q, click) = held();
    let bank = protected(&mut q, "b", 2, 200);
    let card = q.approval();
    // Withdrawing the last visible protected request beside a mode grant
    // must advance the approval revision so a delayed Allow cannot convert
    // the grant to `Opened::User` or drop its pop-up hold.
    assert!(q.withdraw(bank, &owner("b", 2), 250));
    assert_ne!(q.approval(), card);
    assert!(!q.allow_matching(card, 300, |_| true));
    // Even with the current revision, `allow_matching` with zero matching
    // visible `ask_only` requests leaves the mode grant and pop-up hold intact.
    assert!(!q.allow_matching(q.approval(), 300, |_| true));
    assert_eq!(q.mode_grant(), Some(Mode::Auto));
    assert_eq!(q.popup_hold().map(|h| h.request), Some(click));

    // Same invariant when a protected request is hidden by `visible` (lapsed)
    // or its display enters Takeover.
    let bank2 = protected(&mut q, "b", 2, 310);
    let card2 = q.approval();
    assert!(!q.allow_matching(card2, 320, |id| id != bank2));
    assert_eq!(q.mode_grant(), Some(Mode::Auto));
    assert_eq!(q.popup_hold().map(|h| h.request), Some(click));

    q.takeover(2, true, 330);
    assert_ne!(q.approval(), card2);
    assert!(!q.allow_matching(card2, 340, |_| true));
    assert!(!q.allow_matching(q.approval(), 340, |_| true));
    assert_eq!(q.mode_grant(), Some(Mode::Auto));
    assert_eq!(q.popup_hold().map(|h| h.request), Some(click));
}
