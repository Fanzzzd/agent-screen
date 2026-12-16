use super::*;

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
