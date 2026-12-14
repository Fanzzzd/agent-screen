use super::{AgentDisplay, History, RestoreCase, Unlisted, sample, unknown};

#[test]
fn overlapping_read_then_theft_raises_nothing() {
    // User was on A (10); existing window B (20) is read WHILE user input
    // lands (e.g. switching B -> C), then follow-up sees agent window (99).
    // Neither A nor B may be raised, regardless of `capture_ambiguous`.
    let samples = [sample(Some(20), true, true), sample(Some(99), true, false)];
    for capture_ambiguous in [false, true] {
        let res = RestoreCase::new(10, 99, &[10, 20])
            .ambiguous(capture_ambiguous)
            .run(&samples);
        assert_eq!(
            res.out,
            unknown(10),
            "capture_ambiguous={capture_ambiguous}"
        );
        assert!(res.raised.is_empty(), "must never raise stale A or B");
    }
}

#[test]
fn calm_follow_up_confirms_the_switched_window() {
    // If the follow-up read calmly confirms B (no input during read),
    // focus still resolves to UserSwitched(20).
    let res = RestoreCase::new(10, 99, &[10, 20]).ambiguous(true).run(&[
        sample(Some(20), true, true),
        sample(Some(20), true, false),
        sample(Some(20), true, false),
    ]);
    assert_eq!(res.out, Ok(Some(20)));
    assert!(
        res.attempts.is_empty(),
        "must not restore on confirmed user switch"
    );
}

#[test]
fn overlapping_confirmation_does_not_confirm_a_switch() {
    // Calm read of existing B followed by an overlapping confirmation read
    // (`acted_during_read = true`) must NOT confirm `UserSwitched(B)`.
    let res = RestoreCase::new(10, 99, &[10, 20]).run(&[
        sample(Some(20), true, false),
        sample(Some(20), true, true),
        sample(Some(99), true, false),
    ]);
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
}

#[test]
fn new_window_read_during_input_is_unknown() {
    // New standard window (`!in_before`) whose first read overlapped user
    // input must return `Unknown` rather than letting a calm retry count
    // that same keystroke as `ActedBefore` and adopt an agent-opened window.
    let res = RestoreCase::new(10, 99, &[10]).run(&[
        sample(Some(77), false, true),
        sample(Some(77), true, false),
        sample(Some(77), true, false),
    ]);
    assert_eq!(res.out, unknown(10));
    assert!(res.attempts.is_empty(), "must not restore on Unknown");
}

#[test]
fn overlapping_read_of_active_user_then_theft_is_unknown() {
    // 1. Overlapping read of `active_user` (10) followed by agent theft (99)
    // must re-sample instead of returning `Kept`, and refuse restoration
    // (`Unknown`) rather than raising stale 10 over a possible switch to B.
    let res = RestoreCase::new(10, 99, &[10]).run(&[
        sample(Some(10), false, true),
        sample(Some(99), true, false),
        sample(Some(99), true, false),
    ]);
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
}

#[test]
fn overlapping_confirmation_reporting_the_agent_does_not_record_b() {
    // 2. Calm read of B followed by overlapping confirmation reporting the
    // agent window (99) must NOT record B and later raise B over C.
    let res = RestoreCase::new(10, 99, &[10, 20]).run(&[
        sample(Some(20), true, false),
        sample(Some(99), true, true),
        sample(Some(99), true, false),
    ]);
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
}

#[test]
fn new_standard_window_read_during_input_then_existing_b() {
    // 3. New standard window X (77) read during input, then existing B (20)
    // calmly, then agent (99) calmly, then inside `make_main_if` X (77) is
    // read calmly with `acted_before = true`: must still return `Unknown`
    // rather than adopting X as `UserSwitched(77)`.
    let res = RestoreCase::new(10, 99, &[10, 20]).run(&[
        sample(Some(77), false, true),
        sample(Some(20), true, false),
        sample(Some(99), true, false),
        sample(Some(77), true, false),
    ]);
    assert_eq!(res.out, unknown(20));
    assert!(res.raised.is_empty());
}

#[test]
fn overlapping_read_of_a_then_calm_theft_is_not_restored() {
    // 4. Overlapping read of active user window A (10) followed by calm
    // agent window (99) must NOT authorize raising stale A (user could have
    // switched to B during the overlapping read before the theft).
    let res = RestoreCase::new(10, 99, &[10, 20])
        .run(&[sample(Some(10), false, true), sample(Some(99), true, false)]);
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
}

#[test]
fn unlisted_window_during_input_is_not_recorded_as_stolen() {
    // 5. New window X (77) whose CG bounds are not yet listed (`Unlisted`)
    // during input overlap must NOT be recorded in `known_stolen`: when
    // seen again on restore recheck it must return `Unknown` rather than
    // raising stale A (10) over X.
    let mut history = History::default();
    let res = RestoreCase::new(10, 99, &[10, 20])
        .placement(AgentDisplay)
        .placement_for(77, Unlisted)
        .run_in(
            &mut history,
            &[sample(Some(77), false, true), sample(Some(99), true, false)],
        );
    assert_eq!(res.out, unknown(10));
    assert!(res.raised.is_empty());
    assert!(!history.stolen.contains(&77));
    assert!(history.ambiguous.contains(&77));
}

#[test]
fn ambiguous_new_window_persists_into_the_post_watch_check() {
    // 6. Ambiguous new window X (77) observed overlapping input during the
    // immediate check (which settles calmly back on A -> Kept) persists its
    // ambiguity into the post-watch check, so the post-watch check cannot
    // adopt X as UserSwitched(77) or raise X after a later theft.
    let mut history = History::default();
    let res1 = RestoreCase::new(10, 99, &[10, 20]).run_in(
        &mut history,
        &[sample(Some(77), false, true), sample(Some(10), true, false)],
    );
    assert_eq!(res1.out, Ok(None));
    assert!(history.ambiguous.contains(&77));

    let res2 = RestoreCase::new(10, 99, &[10, 20]).run_in(
        &mut history,
        &[sample(Some(77), true, false), sample(Some(99), true, false)],
    );
    assert_eq!(res2.out, unknown(10));
    assert!(res2.raised.is_empty());
}
