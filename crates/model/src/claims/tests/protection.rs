use super::*;

#[test]
fn an_ordered_out_window_releases_only_its_unchanged_claim() {
    let mut claims = Claims::new();
    claims.add_display(3);
    claims.add_display(4);
    claims.claim(7, 3);
    claims.claim(8, 3);
    let before = claims.generation_of(7);
    claims.claim(7, 3);
    assert!(!claims.closed_before_return(3, 7, before));
    claims.begin_move(7);
    assert!(!claims.closed_before_return(3, 7, claims.generation_of(7)));
    claims.end_move(7);
    assert!(!claims.closed_before_return(4, 7, claims.generation_of(7)));
    assert_eq!(claims.display_of(7), Some(3));
    assert!(claims.closed_before_return(3, 7, claims.generation_of(7)));
    assert_eq!(claims.display_of(7), None);
    assert_eq!(claims.display_of(8), Some(3));
    assert!(claims.closed_before_return(3, 7, None));
}

#[test]
fn transit_needs_the_same_exclusive_claims_across_the_probe() {
    let mut claims = Claims::new();
    claims.add_display(3);
    claims.add_display(4);
    let targets = [WindowTarget {
        pid: 5,
        window_id: 7,
    }];
    assert!(claims.settled_on(3, &targets).is_none());
    claims.claim(7, 3);
    claims.claim(8, 4);
    let before = claims.settled_on(3, &targets).unwrap();
    claims.begin_move(7);
    assert!(claims.settled_on(3, &targets).is_none());
    claims.end_move(7);
    assert_ne!(claims.settled_on(3, &targets).unwrap(), before);
    claims.claim(8, 3);
    assert!(claims.settled_on(3, &targets).is_none());
}

#[test]
fn live_claim_rejects_until_move_ends_while_display_of_keeps_protection() {
    let mut claims = Claims::new();
    claims.add_display(3);
    assert_eq!(claims.live_claim(7), None);
    claims.begin_move(7);
    claims.claim(7, 3);
    let (display, before) = claims.live_claim(7).expect("active claim");
    assert_eq!(display, 3);
    assert_eq!(claims.display_of(7), Some(3));
    assert_eq!(claims.generation_of(7), Some(before));

    // Releasing while a move is active transitions to UntilMoveEnds:
    // protection stays in display_of until end_move, but live_claim rejects it.
    assert!(claims.release(7));
    assert_eq!(claims.display_of(7), Some(3));
    assert_eq!(claims.live_claim(7), None);
    assert_eq!(claims.generation_of(7), None);

    assert!(claims.end_move(7));
    assert_eq!(claims.display_of(7), None);
    assert_eq!(claims.live_claim(7), None);

    // Removing the display while a move is active also clears live_claim.
    claims.add_display(4);
    claims.begin_move(8);
    claims.claim(8, 4);
    assert!(claims.live_claim(8).is_some());
    assert!(claims.remove_display(4));
    assert_eq!(claims.live_claim(8), None);
    assert_eq!(claims.display_of(8), None);
}

#[test]
fn live_claim_survives_nested_moves_and_changes_on_same_display_reclaim() {
    let mut claims = Claims::new();
    claims.add_display(3);
    claims.begin_move(7);
    claims.claim(7, 3);
    let (display, claim_gen) = claims.live_claim(7).expect("active claim");
    assert_eq!(display, 3);
    let move_gen = claims.generation_of(7).expect("move generation");

    // Nested move (e.g. with_moves_direct_if during AX resize/fallback) bumps
    // generation_of for stranding checks without invalidating live_claim.
    claims.begin_move(7);
    assert_eq!(claims.live_claim(7), Some((3, claim_gen)));
    assert_ne!(claims.generation_of(7), Some(move_gen));
    assert!(!claims.end_move(7));
    assert_eq!(claims.live_claim(7), Some((3, claim_gen)));

    // Release + reclaim on the same display assigns a strictly new claim generation.
    assert!(claims.release(7));
    assert_eq!(claims.live_claim(7), None);
    claims.claim(7, 3);
    let (reclaimed_display, reclaimed_gen) = claims.live_claim(7).expect("reclaimed");
    assert_eq!(reclaimed_display, 3);
    assert_ne!(reclaimed_gen, claim_gen);
}

#[test]
fn a_display_going_takes_its_windows_claims_with_it() {
    let mut claims = Claims::default();
    claims.add_display(3);
    claims.add_display(4);
    claims.claim(7, 3);
    claims.claim(8, 4);
    assert!(claims.remove_display(3));
    assert_eq!(
        claims.to_json(),
        r#"{"version":1,"displays":[4],"windows":[8]}"#
    );
    claims.release(8);
    claims.remove_display(4);
    assert!(claims.is_empty());
}

#[test]
fn a_window_claimed_for_another_display_is_published_there() {
    let mut state = Publication::new();
    let writes = std::cell::Cell::new(0);
    let write = |_: &Claims| -> Result<(), ()> {
        writes.set(writes.get() + 1);
        Ok(())
    };
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.add_display(4), write).unwrap();
    state.publish(false, |c| c.claim(7, 4), write).unwrap();
    assert_eq!(writes.get(), 3);
    // Home to display 3: the file reads the same, and isn't written.
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    assert_eq!(writes.get(), 3);
    assert_eq!(state.published().display_of(7), Some(3));
}

#[test]
fn unlocking_after_wake_keeps_the_wake_checks_on_the_same_layout() {
    let mut state = Publication::new();
    let write = |_: &Claims| Ok::<_, ()>(());
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    let seen = [(7, state.desired().generation_of(7).unwrap())];
    let wake = crate::test_instant();
    let unlock = wake + Duration::from_secs(2);
    let mut checks = crate::regather::ClaimChecks::default();
    assert!(checks.schedule(wake));
    assert!(!checks.schedule(unlock));
    // Both notifications precede the first frame read. No tidy intervenes.
    let mut observations = Vec::new();
    while let Some(now) = checks.next_deadline() {
        observations.push(now.duration_since(wake).as_secs());
        let due = state.observe(1, &seen, now);
        if !state.reconcile(&due, &seen, write).unwrap().is_empty() {
            break;
        }
        checks.completed(now, now);
    }
    assert_eq!(observations, [3, 5, 7]);
    assert_eq!(state.published().display_of(7), None);
}

#[test]
fn regather_allows_the_full_grace_after_a_delayed_first_observation() {
    let mut state = Publication::new();
    let write = |_: &Claims| Ok::<_, ()>(());
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    let seen = [(7, state.desired().generation_of(7).unwrap())];
    let start = crate::test_instant();
    let mut checks = crate::regather::ClaimChecks::default();
    checks.schedule(start);
    let first = checks.next_deadline().unwrap();
    // The frame read started at 3 s, but returned at 4.5 s.
    let observed = first + Duration::from_millis(1500);
    assert!(state.observe(1, &seen, observed).is_empty());
    checks.completed(first, observed);
    let second = checks.next_deadline().unwrap();
    let due = state.observe(1, &seen, second);
    assert_eq!(state.reconcile(&due, &seen, write).unwrap(), [7]);
    assert_eq!(state.published().display_of(7), None);
    assert_eq!(second, start + Duration::from_millis(8500));
}

#[test]
fn regather_releases_a_window_first_seen_by_tidy_after_a_slow_check() {
    let mut state = Publication::new();
    let write = |_: &Claims| Ok::<_, ()>(());
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    let start = crate::test_instant();
    let mut checks = crate::regather::ClaimChecks::default();
    checks.schedule(start);
    let first = checks.next_deadline().unwrap();
    let finished = start + Duration::from_millis(4500);
    assert!(state.observe(1, &[], finished).is_empty());
    checks.completed(first, finished);

    // The window leaves after regather's first read. Tidy sees it at 5 s.
    let seen = [(7, state.desired().generation_of(7).unwrap())];
    assert!(
        state
            .observe(1, &seen, start + Duration::from_secs(5))
            .is_empty()
    );
    let follow_up = checks.next_deadline().unwrap();
    let due = state.observe(1, &seen, follow_up);
    assert_eq!(state.reconcile(&due, &seen, write).unwrap(), [7]);
    assert_eq!(state.published().display_of(7), None);
    assert_eq!(follow_up, start + Duration::from_millis(8500));
}

#[test]
fn regather_releases_a_window_back_at_2500_ms_by_seven_seconds() {
    let mut state = Publication::new();
    let write = |_: &Claims| Ok::<_, ()>(());
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    let seen = [(7, state.desired().generation_of(7).unwrap())];
    let start = crate::test_instant();
    let mut observed = Vec::new();
    // An unrelated window's AX call spans both checks. No tidy runs.
    state.begin_move(8);
    let mut checks = crate::regather::ClaimChecks::default();
    checks.schedule(start);
    while let Some(now) = checks.next_deadline() {
        checks.completed(now, now);
        if now < start + Duration::from_millis(2500) {
            continue;
        }
        observed.push(now.duration_since(start));
        let due = state.observe(1, &seen, now);
        if !state.reconcile(&due, &seen, write).unwrap().is_empty() {
            break;
        }
    }
    assert_eq!(observed, [Duration::from_secs(3), Duration::from_secs(7)]);
    assert_eq!(state.published().display_of(7), None);
    state.publish(false, |c| c.end_move(8), write).unwrap();
}

#[test]
fn a_reserved_window_stays_in_the_file_until_the_last_move_ends() {
    let mut state = Publication::new();
    let file = std::cell::RefCell::new(String::new());
    let write = |c: &Claims| {
        *file.borrow_mut() = c.to_json();
        Ok::<_, ()>(())
    };
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    let protected = file.borrow().clone();
    state.begin_move(7);
    state.begin_move(7);
    state.publish(false, |c| c.release(7), write).unwrap();
    assert_eq!(*file.borrow(), protected);
    state.publish(false, |c| c.end_move(7), write).unwrap();
    assert_eq!(*file.borrow(), protected);
    state.publish(false, |c| c.end_move(7), write).unwrap();
    assert_eq!(
        *file.borrow(),
        r#"{"version":1,"displays":[3],"windows":[]}"#
    );
}

#[test]
fn workspace_return_waits_for_all_reservations_and_a_published_withdrawal() {
    let mut state = Publication::new();
    let write = |_: &Claims| Ok::<_, &str>(());
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    state.begin_move(7);
    state.begin_move(7);
    for _ in 0..2 {
        assert_eq!(
            state.withdraw_for_workspace(7, write),
            Ok(WorkspaceReturn::Defer)
        );
        state.publish(false, |c| c.end_move(7), write).unwrap();
        assert_eq!(state.published().display_of(7), Some(3));
    }
    assert_eq!(
        state.withdraw_for_workspace(7, |_| Err("disk full")),
        Err("disk full")
    );
    assert_eq!(state.desired().display_of(7), Some(3));
    assert_eq!(state.published().display_of(7), Some(3));
    assert_eq!(
        state.withdraw_for_workspace(7, write),
        Ok(WorkspaceReturn::Ready { previous: Some(3) })
    );
    assert_eq!(state.published().display_of(7), None);
}

#[test]
fn a_same_display_reclaim_after_the_last_observation_survives_publication() {
    let mut state = Publication::new();
    let file = std::cell::RefCell::new(String::new());
    let write = |c: &Claims| {
        *file.borrow_mut() = c.to_json();
        Ok::<_, ()>(())
    };
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    state.publish(false, |c| c.claim(8, 3), write).unwrap();
    let observed = state.desired().generation_of(7);
    let seen = [
        (7, observed.unwrap()),
        (8, state.desired().generation_of(8).unwrap()),
    ];
    let start = crate::test_instant();
    assert!(state.observe(1, &seen, start).is_empty());
    let due = state.observe(1, &seen, start + Duration::from_secs(3));
    assert_eq!(due, seen);

    // Pause after both frame reads. A new placement reclaims the same
    // window on the same display before the old round gets the lock.
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    state
        .publish(
            false,
            |c| {
                assert!(!c.returned(7, observed));
                false
            },
            write,
        )
        .unwrap();
    assert_eq!(state.reconcile(&due, &seen, write).unwrap(), [8]);
    assert_eq!(
        *file.borrow(),
        r#"{"version":1,"displays":[3],"windows":[7]}"#
    );
    assert_eq!(state.published().display_of(7), Some(3));
}

#[test]
fn a_reclaim_cancels_a_return_waiting_for_the_last_move() {
    let mut claims = Claims::new();
    claims.add_display(3);
    claims.begin_move(7);
    assert_eq!(
        claims.to_json(),
        r#"{"version":1,"displays":[3],"windows":[]}"#
    );
    claims.claim(7, 3);
    assert!(claims.returned(7, claims.generation_of(7)));
    claims.claim(7, 3);
    claims.end_move(7);
    assert_eq!(claims.display_of(7), Some(3));
}

#[test]
fn a_failed_write_at_move_end_retries_the_current_protection_set() {
    let mut state = Publication::new();
    let write = |_: &Claims| Ok::<_, &str>(());
    state.publish(false, |c| c.add_display(3), write).unwrap();
    state.publish(false, |c| c.claim(7, 3), write).unwrap();
    state.begin_move(7);
    state.publish(false, |c| c.release(7), write).unwrap();
    state.publish(false, |c| c.claim(8, 3), write).unwrap();
    assert_eq!(state.published().display_of(7), Some(3));
    assert_eq!(
        state.publish(false, |c| c.end_move(7), |_| Err("disk full")),
        Err("disk full")
    );
    assert!(state.is_dirty());
    assert_eq!(state.published().display_of(7), Some(3));
    assert_eq!(state.desired().display_of(7), None);
    state.retry(write).unwrap();
    assert_eq!(
        state.published().to_json(),
        r#"{"version":1,"displays":[3],"windows":[8]}"#
    );
}
