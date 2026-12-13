use super::attribute::field;
use super::{
    Duration, INSERT_BUDGET, InsertOutcome, MIN_READ_BUDGET, READ_SLICE, Set, inserted,
    inserted_read, run,
};

/// `inserted` over a field that shows `reads` in turn, the last one for
/// good; `stop_on_read` triggers Takeover during that 1-based read.
fn insert_sim(
    before: Option<&str>,
    value: &str,
    secure: bool,
    reads: &[Option<&str>],
    read_cost: Duration,
    stop_after_pauses: usize,
    stop_during_read: Option<usize>,
) -> (InsertOutcome, usize, Duration, Vec<Duration>) {
    insert_sim_write(
        before,
        value,
        secure,
        true,
        reads,
        read_cost,
        stop_after_pauses,
        stop_during_read,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "test harness mirrors value-insertion verification parameters explicitly"
)]
fn insert_sim_write(
    before: Option<&str>,
    value: &str,
    secure: bool,
    write_confirmed: bool,
    reads: &[Option<&str>],
    read_cost: Duration,
    stop_after_pauses: usize,
    stop_during_read: Option<usize>,
) -> (InsertOutcome, usize, Duration, Vec<Duration>) {
    use crate::mac::ax::StringRead;
    let clock = std::cell::Cell::new(Duration::ZERO);
    let pauses = std::cell::Cell::new(0usize);
    let at = std::cell::Cell::new(0usize);
    let stopped_flag = std::cell::Cell::new(false);
    let budgets = std::cell::RefCell::new(Vec::new());
    let outcome = inserted(
        before,
        value,
        secure,
        write_confirmed,
        |budget| {
            budgets.borrow_mut().push(budget);
            let i = at.get();
            at.set(i + 1);
            let target_spent = read_cost.min(budget);
            if stop_during_read == Some(i + 1) {
                stopped_flag.set(true);
                // Takeover interrupts an in-flight read within READ_SLICE.
                clock.set(clock.get() + target_spent.min(READ_SLICE));
                return StringRead::Unavailable;
            }
            clock.set(clock.get() + target_spent);
            if read_cost > budget {
                return StringRead::Unavailable;
            }
            match reads.get(i).or_else(|| reads.last()).copied().flatten() {
                Some(s) => StringRead::Text(s.into()),
                None => StringRead::NoValue,
            }
        },
        |wait| {
            clock.set(clock.get() + wait);
            pauses.set(pauses.get() + 1);
            if pauses.get() >= stop_after_pauses {
                stopped_flag.set(true);
            }
        },
        || clock.get(),
        || stopped_flag.get(),
    );
    (outcome, at.get(), clock.get(), budgets.into_inner())
}

#[test]
fn inserted_text_shown_late_is_confirmed() {
    let (out, reads, _, _) = insert_sim(
        Some("a"),
        "b",
        false,
        &[Some("a"), Some("a"), Some("ab")],
        Duration::ZERO,
        usize::MAX,
        None,
    );
    assert_eq!(out, InsertOutcome::Applied);
    assert_eq!(reads, 3);
}

#[test]
fn inserted_text_in_a_password_field_is_trusted() {
    let (out, reads, _, _) = insert_sim(
        Some(""),
        "pw",
        true,
        &[Some("\u{2022}\u{2022}")],
        Duration::ZERO,
        usize::MAX,
        None,
    );
    assert_eq!(out, InsertOutcome::Applied);
    assert_eq!(reads, 0);
}

#[test]
fn inserted_text_that_never_shows_fails_within_budget() {
    let (out, reads, elapsed, budgets) = insert_sim(
        Some("a"),
        "b",
        false,
        &[Some("a")],
        Duration::ZERO,
        usize::MAX,
        None,
    );
    assert_eq!(out, InsertOutcome::Unchanged);
    assert!(
        elapsed <= INSERT_BUDGET,
        "elapsed {elapsed:?} > {INSERT_BUDGET:?}"
    );
    assert_eq!(reads, 20);
    assert!(budgets.iter().all(|&b| b >= MIN_READ_BUDGET));

    // A 150 ms AX read (slower than READ_SLICE 100 ms) stays in flight and
    // confirms the write on attempt #1 instead of timing out every 100 ms.
    let (out, reads, elapsed, budgets) = insert_sim(
        Some("a"),
        "b",
        false,
        &[Some("ab")],
        Duration::from_millis(150),
        usize::MAX,
        None,
    );
    assert_eq!(out, InsertOutcome::Applied);
    assert_eq!(reads, 1);
    assert_eq!(elapsed, Duration::from_millis(150));
    assert_eq!(budgets, vec![INSERT_BUDGET]);

    // Slow AX reads (350 ms each): read 1 uses 350 ms (budget 600 ms),
    // pause 30 ms (380 ms), read 2 gets remaining budget 220 ms and times
    // out at 600 ms -> returns TimedOut (NEVER Applied even when before == None,
    // and NEVER Unchanged telling the agent to type duplicate text).
    let (out, reads, elapsed, budgets) = insert_sim(
        None,
        "b",
        false,
        &[Some("a")],
        Duration::from_millis(350),
        usize::MAX,
        None,
    );
    assert_eq!(out, InsertOutcome::TimedOut);
    assert_eq!(elapsed, INSERT_BUDGET);
    assert_eq!(reads, 2);
    assert_eq!(
        budgets,
        vec![Duration::from_millis(600), Duration::from_millis(220)]
    );

    // Takeover during a 350 ms hung read stops within one READ_SLICE (100 ms).
    let (out, reads, elapsed, _) = insert_sim(
        Some("a"),
        "b",
        false,
        &[Some("a")],
        Duration::from_millis(350),
        usize::MAX,
        Some(1),
    );
    assert_eq!(out, InsertOutcome::Stopped);
    assert_eq!(reads, 1);
    assert_eq!(elapsed, READ_SLICE);

    // App transforms inserted text (e.g. capitalizing "hello" -> "Hello"):
    // must return ChangedOther (NOT Unchanged) so caller inspects instead
    // of typing duplicate text.
    let (out, _, _, _) = insert_sim(
        Some(""),
        "hello",
        false,
        &[Some("Hello")],
        Duration::ZERO,
        usize::MAX,
        None,
    );
    assert_eq!(out, InsertOutcome::ChangedOther);

    // When `before` was unreadable and readback sees text without an exact
    // substring match, return ChangedOther (cannot prove unchanged).
    let (out, _, _, _) = insert_sim(
        None,
        "hello",
        false,
        &[Some("Hello")],
        Duration::ZERO,
        usize::MAX,
        None,
    );
    assert_eq!(out, InsertOutcome::ChangedOther);
}

#[test]
fn insert_none_applies_to_unreadable_and_empty_but_not_a_vanished_value() {
    // Truly unreadable element (before = None, read = None) -> Applied.
    assert_eq!(
        insert_sim(None, "b", false, &[None], Duration::ZERO, usize::MAX, None).0,
        InsertOutcome::Applied
    );
    // Empty input -> Applied.
    assert_eq!(
        insert_sim(
            None,
            "",
            false,
            &[Some("a")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::Applied
    );
    // Readable before (`Some("a")`), then `NoValue` -> value disappeared so
    // we cannot prove it stayed unchanged; must NOT return Applied or
    // Unchanged (do not advise retyping).
    assert_eq!(
        insert_sim(
            Some("a"),
            "b",
            false,
            &[None],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::ChangedOther
    );
}

#[test]
fn an_uncertain_write_is_not_applied_without_readback() {
    // Uncertain write (`write_confirmed = false`): secure, empty, and
    // unreadable (`None`) MUST NOT return Applied!
    assert_eq!(
        insert_sim_write(
            Some(""),
            "pw",
            true,
            false,
            &[None],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::WriteUncertain
    );
    assert_eq!(
        insert_sim_write(
            Some("a"),
            "",
            false,
            false,
            &[Some("a")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::WriteUncertain
    );
    assert_eq!(
        insert_sim_write(
            None,
            "b",
            false,
            false,
            &[None],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::WriteUncertain
    );
}

#[test]
fn an_uncertain_write_needs_its_text_to_show() {
    // Uncertain write whose readback positively confirms the inserted text -> Applied!
    assert_eq!(
        insert_sim_write(
            Some("a"),
            "b",
            false,
            false,
            &[Some("ab")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::Applied
    );
    // Uncertain whitespace-only insert must NOT match an unrelated edit.
    assert_eq!(
        insert_sim_write(
            Some("hi"),
            "   ",
            false,
            false,
            &[Some("hi!")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::ChangedOther
    );
    // Uncertain insert whose text already existed must NOT match an unrelated edit.
    assert_eq!(
        insert_sim_write(
            Some("hello world"),
            "world",
            false,
            false,
            &[Some("hello world!")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::ChangedOther
    );
    // Uncertain insert with unreadable `before` must NOT report Applied.
    assert_eq!(
        insert_sim_write(
            None,
            "world",
            false,
            false,
            &[Some("hello world")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::WriteUncertain
    );
}

#[test]
fn a_confirmed_blank_or_existing_insert_needs_more_occurrences() {
    // Confirmed whitespace-only insert with unreadable `before` cannot prove
    // an occurrence increase on `NoValue` or arbitrary matching text.
    assert_eq!(
        insert_sim(
            None,
            "   ",
            false,
            &[None],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::ChangedOther
    );
    assert_eq!(
        insert_sim(
            None,
            "   ",
            false,
            &[Some("hi   ")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::ChangedOther
    );
    // Confirmed whitespace-only insert into a secure field cannot verify
    // an occurrence increase against masked/absent readback.
    assert_eq!(
        insert_sim(
            Some("\u{2022}"),
            "   ",
            true,
            &[None],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::WriteUncertain
    );
    // Confirmed insert whose text already existed must NOT report Applied
    // on an unrelated edit; it reports Applied only when occurrences increase.
    assert_eq!(
        insert_sim(
            Some("hello world"),
            "world",
            false,
            &[Some("hello world!")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::ChangedOther
    );
    assert_eq!(
        insert_sim(
            Some("hello world"),
            "world",
            false,
            &[Some("hello world world")],
            Duration::ZERO,
            usize::MAX,
            None
        )
        .0,
        InsertOutcome::Applied
    );
}

#[test]
fn an_unavailable_baseline_is_never_applied() {
    // Baseline read timeout (`StringRead::Unavailable`) must NEVER treat
    // preexisting text or `NoValue` on readback as `Applied`.
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_unavail_text = inserted_read(
        &crate::mac::ax::StringRead::Unavailable,
        None,
        "world",
        false,
        true,
        |_| crate::mac::ax::StringRead::Text("hello world".into()),
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_unavail_text, InsertOutcome::ChangedOther);
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_unavail_novalue = inserted_read(
        &crate::mac::ax::StringRead::Unavailable,
        None,
        "world",
        false,
        true,
        |_| crate::mac::ax::StringRead::NoValue,
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_unavail_novalue, InsertOutcome::ChangedOther);
}

#[test]
fn a_replaced_selection_must_match_the_expected_text() {
    // Replacing selected `"old abc"` with `"abc"` preserves the occurrence
    // count (1 -> 1) yet matches the exact selected-range replacement.
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_replace_same_count = inserted_read(
        &crate::mac::ax::StringRead::Text("old abc".into()),
        Some((0, 7)),
        "abc",
        false,
        true,
        |_| crate::mac::ax::StringRead::Text("abc".into()),
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_replace_same_count, InsertOutcome::Applied);
    // Unrelated edit `"old abc"` -> `"new abc"` with selection `(0, 7)`
    // does not match expected `"abc"` and must NOT report Applied.
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_unrelated_replace = inserted_read(
        &crate::mac::ax::StringRead::Text("old abc".into()),
        Some((0, 7)),
        "abc",
        false,
        true,
        |_| crate::mac::ax::StringRead::Text("new abc".into()),
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_unrelated_replace, InsertOutcome::ChangedOther);
    // Unrelated edit `"old abc"` -> `"new abc abc"` with all of `"old abc"`
    // selected increases `abc` count from 1 to 2, yet does NOT match
    // expected replacement `"abc"` and must NOT report Applied (even after
    // an uncertain write).
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_unrelated_higher_count = inserted_read(
        &crate::mac::ax::StringRead::Text("old abc".into()),
        Some((0, 7)),
        "abc",
        false,
        false,
        |_| crate::mac::ax::StringRead::Text("new abc abc".into()),
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_unrelated_higher_count, InsertOutcome::ChangedOther);
    // Known caret `(0, 0)` in `"old"` inserting `"abc"` expects `"abcold"`,
    // so unrelated readback `"old abc"` must NOT report Applied.
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_caret_mismatch = inserted_read(
        &crate::mac::ax::StringRead::Text("old".into()),
        Some((0, 0)),
        "abc",
        false,
        true,
        |_| crate::mac::ax::StringRead::Text("old abc".into()),
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_caret_mismatch, InsertOutcome::ChangedOther);
    // Known caret `(0, 0)` in `"old"` inserting `"abc"` -> `"abcold"` succeeds.
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_caret_match = inserted_read(
        &crate::mac::ax::StringRead::Text("old".into()),
        Some((0, 0)),
        "abc",
        false,
        true,
        |_| crate::mac::ax::StringRead::Text("abcold".into()),
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_caret_match, InsertOutcome::Applied);
}

#[test]
fn an_identity_replacement_applies_or_stays_uncertain() {
    // Replacing selected `"abc"` `(0, 3)` with identical `"abc"`:
    // confirmed write reports `Applied` (never `Unchanged` advising retype),
    // uncertain write reports `WriteUncertain` (never `Unchanged` or `Applied`).
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_identity_confirmed = inserted_read(
        &crate::mac::ax::StringRead::Text("abc".into()),
        Some((0, 3)),
        "abc",
        false,
        true,
        |_| crate::mac::ax::StringRead::Text("abc".into()),
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_identity_confirmed, InsertOutcome::Applied);
    let clock = std::cell::Cell::new(Duration::ZERO);
    let out_identity_uncertain = inserted_read(
        &crate::mac::ax::StringRead::Text("abc".into()),
        Some((0, 3)),
        "abc",
        false,
        false,
        |_| crate::mac::ax::StringRead::Text("abc".into()),
        |d| clock.set(clock.get() + d),
        || clock.get(),
        || false,
    );
    assert_eq!(out_identity_uncertain, InsertOutcome::WriteUncertain);
}

#[test]
fn an_exhausted_budget_times_out_and_a_password_fails_with_guidance() {
    // Budget exhausted before any read runs (even when `before` is None)
    // must return TimedOut, NEVER Unchanged recommending retyping.
    let out_no_read = inserted(
        None,
        "hello",
        false,
        true,
        |_| panic!("must not read when budget exhausted"),
        |_| {},
        || INSERT_BUDGET,
        || false,
    );
    assert_eq!(out_no_read, InsertOutcome::TimedOut);
    // Uncertain password `set_value` fails with inspect guidance, never advising typing again.
    let mut fake = field(&[Some("\u{2022}")]);
    fake.secure = true;
    fake.set = Set::Uncertain;
    let err = run(&mut fake, "secret").unwrap_err();
    assert!(err.message.contains("Inspect"), "{}", err.message);
    assert!(!err.message.contains("type instead"), "{}", err.message);
}

#[test]
fn takeover_during_pause_or_matching_read_stops_insert() {
    let (out, reads, _, _) =
        insert_sim(Some("a"), "b", false, &[Some("a")], Duration::ZERO, 1, None);
    assert_eq!(out, InsertOutcome::Stopped);
    assert_eq!(reads, 1);

    // Takeover occurring during a matching read must report Stopped, not Applied.
    let (out, reads, _, _) = insert_sim(
        Some("a"),
        "b",
        false,
        &[Some("ab")],
        Duration::ZERO,
        usize::MAX,
        Some(1),
    );
    assert_eq!(out, InsertOutcome::Stopped);
    assert_eq!(reads, 1);
}
