use super::InsertOutcome::{Applied, ChangedOther, Stopped, TimedOut, Unchanged, WriteUncertain};
use super::attribute::field;
use super::{
    Duration, INSERT_BUDGET, InsertOutcome, MIN_READ_BUDGET, READ_SLICE, Set, inserted_read, run,
};
use crate::mac::ax::StringRead;
use std::cell::{Cell, RefCell};

struct SimResult {
    outcome: InsertOutcome,
    reads: usize,
    elapsed: Duration,
    budgets: Vec<Duration>,
}

/// Simulates `inserted_read` over a field that shows `reads` in turn, the last
/// one for good; `stop_on_read` triggers Takeover during that 1-based read.
struct Sim<'a> {
    before: StringRead,
    selection: Option<(usize, usize)>,
    value: &'a str,
    secure: bool,
    write_confirmed: bool,
    reads: &'a [Option<&'a str>],
    read_cost: Duration,
    stop_after_pauses: usize,
    stop_during_read: Option<usize>,
}

impl<'a> Sim<'a> {
    fn new(before: Option<&str>, value: &'a str) -> Self {
        Self {
            before: before.map_or(StringRead::NoValue, |s| StringRead::Text(s.into())),
            selection: None,
            value,
            secure: false,
            write_confirmed: true,
            reads: &[],
            read_cost: Duration::ZERO,
            stop_after_pauses: usize::MAX,
            stop_during_read: None,
        }
    }

    fn unavailable(value: &'a str) -> Self {
        Self {
            before: StringRead::Unavailable,
            ..Self::new(None, value)
        }
    }

    fn selection(mut self, start: usize, len: usize) -> Self {
        self.selection = Some((start, len));
        self
    }

    fn secure(mut self) -> Self {
        self.secure = true;
        self
    }

    fn unconfirmed(mut self) -> Self {
        self.write_confirmed = false;
        self
    }

    fn reads(mut self, reads: &'a [Option<&'a str>]) -> Self {
        self.reads = reads;
        self
    }

    fn read_cost(mut self, cost: Duration) -> Self {
        self.read_cost = cost;
        self
    }

    fn stop_after(mut self, pauses: usize) -> Self {
        self.stop_after_pauses = pauses;
        self
    }

    fn stop_on_read(mut self, read: usize) -> Self {
        self.stop_during_read = Some(read);
        self
    }

    fn outcome(self) -> InsertOutcome {
        self.run().outcome
    }

    fn run(self) -> SimResult {
        let Self {
            before,
            selection,
            value,
            secure,
            write_confirmed,
            reads,
            read_cost,
            stop_after_pauses,
            stop_during_read,
        } = self;
        let clock = Cell::new(Duration::ZERO);
        let pauses = Cell::new(0usize);
        let at = Cell::new(0usize);
        let stopped_flag = Cell::new(false);
        let budgets = RefCell::new(Vec::new());
        let outcome = inserted_read(
            &before,
            selection,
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
        SimResult {
            outcome,
            reads: at.get(),
            elapsed: clock.get(),
            budgets: budgets.into_inner(),
        }
    }
}

#[test]
fn inserted_text_shown_late_is_confirmed() {
    let res = Sim::new(Some("a"), "b")
        .reads(&[Some("a"), Some("a"), Some("ab")])
        .run();
    assert_eq!(res.outcome, Applied);
    assert_eq!(res.reads, 3);
}

#[test]
fn inserted_text_in_a_password_field_is_trusted() {
    let res = Sim::new(Some(""), "pw")
        .secure()
        .reads(&[Some("\u{2022}\u{2022}")])
        .run();
    assert_eq!(res.outcome, Applied);
    assert_eq!(res.reads, 0);
}

#[test]
fn inserted_text_that_never_shows_fails_within_budget() {
    let res = Sim::new(Some("a"), "b").reads(&[Some("a")]).run();
    assert_eq!(res.outcome, Unchanged);
    assert!(
        res.elapsed <= INSERT_BUDGET,
        "elapsed {:?} > {INSERT_BUDGET:?}",
        res.elapsed
    );
    assert_eq!(res.reads, 20);
    assert!(res.budgets.iter().all(|&b| b >= MIN_READ_BUDGET));

    // A 150 ms AX read (slower than READ_SLICE 100 ms) stays in flight and
    // confirms the write on attempt #1 instead of timing out every 100 ms.
    let res = Sim::new(Some("a"), "b")
        .reads(&[Some("ab")])
        .read_cost(Duration::from_millis(150))
        .run();
    assert_eq!(res.outcome, Applied);
    assert_eq!(res.reads, 1);
    assert_eq!(res.elapsed, Duration::from_millis(150));
    assert_eq!(res.budgets, [INSERT_BUDGET]);

    // Slow AX reads (350 ms each): read 1 uses 350 ms (budget 600 ms),
    // pause 30 ms (380 ms), read 2 gets remaining budget 220 ms and times
    // out at 600 ms -> returns TimedOut (NEVER Applied even when before == None,
    // and NEVER Unchanged telling the agent to type duplicate text).
    let res = Sim::new(None, "b")
        .reads(&[Some("a")])
        .read_cost(Duration::from_millis(350))
        .run();
    assert_eq!(res.outcome, TimedOut);
    assert_eq!(res.elapsed, INSERT_BUDGET);
    assert_eq!(res.reads, 2);
    assert_eq!(
        res.budgets,
        [Duration::from_millis(600), Duration::from_millis(220)]
    );

    // Takeover during a 350 ms hung read stops within one READ_SLICE (100 ms).
    let res = Sim::new(Some("a"), "b")
        .reads(&[Some("a")])
        .read_cost(Duration::from_millis(350))
        .stop_on_read(1)
        .run();
    assert_eq!(res.outcome, Stopped);
    assert_eq!(res.reads, 1);
    assert_eq!(res.elapsed, READ_SLICE);

    // App transforms inserted text (e.g. capitalizing "hello" -> "Hello"):
    // must return ChangedOther (NOT Unchanged) so caller inspects instead
    // of typing duplicate text.
    assert_eq!(
        Sim::new(Some(""), "hello")
            .reads(&[Some("Hello")])
            .outcome(),
        ChangedOther
    );

    // When `before` was unreadable and readback sees text without an exact
    // substring match, return ChangedOther (cannot prove unchanged).
    assert_eq!(
        Sim::new(None, "hello").reads(&[Some("Hello")]).outcome(),
        ChangedOther
    );
}

#[test]
fn insert_none_applies_to_unreadable_and_empty_but_not_a_vanished_value() {
    // Truly unreadable element (before = None, read = None) -> Applied.
    assert_eq!(Sim::new(None, "b").reads(&[None]).outcome(), Applied);
    // Empty input -> Applied.
    assert_eq!(Sim::new(None, "").reads(&[Some("a")]).outcome(), Applied);
    // Readable before (`Some("a")`), then `NoValue` -> value disappeared so
    // we cannot prove it stayed unchanged; must NOT return Applied or
    // Unchanged (do not advise retyping).
    assert_eq!(
        Sim::new(Some("a"), "b").reads(&[None]).outcome(),
        ChangedOther
    );
}

#[test]
fn an_uncertain_write_is_not_applied_without_readback() {
    // Uncertain write (`write_confirmed = false`): secure, empty, and
    // unreadable (`None`) MUST NOT return Applied!
    assert_eq!(
        Sim::new(Some(""), "pw")
            .secure()
            .unconfirmed()
            .reads(&[None])
            .outcome(),
        WriteUncertain
    );
    assert_eq!(
        Sim::new(Some("a"), "")
            .unconfirmed()
            .reads(&[Some("a")])
            .outcome(),
        WriteUncertain
    );
    assert_eq!(
        Sim::new(None, "b").unconfirmed().reads(&[None]).outcome(),
        WriteUncertain
    );
}

#[test]
fn an_uncertain_write_needs_its_text_to_show() {
    // Uncertain write whose readback positively confirms the inserted text -> Applied!
    assert_eq!(
        Sim::new(Some("a"), "b")
            .unconfirmed()
            .reads(&[Some("ab")])
            .outcome(),
        Applied
    );
    // Uncertain whitespace-only insert must NOT match an unrelated edit.
    assert_eq!(
        Sim::new(Some("hi"), "   ")
            .unconfirmed()
            .reads(&[Some("hi!")])
            .outcome(),
        ChangedOther
    );
    // Uncertain insert whose text already existed must NOT match an unrelated edit.
    assert_eq!(
        Sim::new(Some("hello world"), "world")
            .unconfirmed()
            .reads(&[Some("hello world!")])
            .outcome(),
        ChangedOther
    );
    // Uncertain insert with unreadable `before` must NOT report Applied.
    assert_eq!(
        Sim::new(None, "world")
            .unconfirmed()
            .reads(&[Some("hello world")])
            .outcome(),
        WriteUncertain
    );
}

#[test]
fn a_confirmed_blank_or_existing_insert_needs_more_occurrences() {
    // Confirmed whitespace-only insert with unreadable `before` cannot prove
    // an occurrence increase on `NoValue` or arbitrary matching text.
    assert_eq!(Sim::new(None, "   ").reads(&[None]).outcome(), ChangedOther);
    assert_eq!(
        Sim::new(None, "   ").reads(&[Some("hi   ")]).outcome(),
        ChangedOther
    );
    // Confirmed whitespace-only insert into a secure field cannot verify
    // an occurrence increase against masked/absent readback.
    assert_eq!(
        Sim::new(Some("\u{2022}"), "   ")
            .secure()
            .reads(&[None])
            .outcome(),
        WriteUncertain
    );
    // Confirmed insert whose text already existed must NOT report Applied
    // on an unrelated edit; it reports Applied only when occurrences increase.
    assert_eq!(
        Sim::new(Some("hello world"), "world")
            .reads(&[Some("hello world!")])
            .outcome(),
        ChangedOther
    );
    assert_eq!(
        Sim::new(Some("hello world"), "world")
            .reads(&[Some("hello world world")])
            .outcome(),
        Applied
    );
}

#[test]
fn an_unavailable_baseline_is_never_applied() {
    // Baseline read timeout (`StringRead::Unavailable`) must NEVER treat
    // preexisting text or `NoValue` on readback as `Applied`.
    assert_eq!(
        Sim::unavailable("world")
            .reads(&[Some("hello world")])
            .outcome(),
        ChangedOther
    );
    assert_eq!(
        Sim::unavailable("world").reads(&[None]).outcome(),
        ChangedOther
    );
}

#[test]
fn a_replaced_selection_must_match_the_expected_text() {
    // Replacing selected `"old abc"` with `"abc"` preserves the occurrence
    // count (1 -> 1) yet matches the exact selected-range replacement.
    assert_eq!(
        Sim::new(Some("old abc"), "abc")
            .selection(0, 7)
            .reads(&[Some("abc")])
            .outcome(),
        Applied
    );
    // Unrelated edit `"old abc"` -> `"new abc"` with selection `(0, 7)`
    // does not match expected `"abc"` and must NOT report Applied.
    assert_eq!(
        Sim::new(Some("old abc"), "abc")
            .selection(0, 7)
            .reads(&[Some("new abc")])
            .outcome(),
        ChangedOther
    );
    // Unrelated edit `"old abc"` -> `"new abc abc"` with all of `"old abc"`
    // selected increases `abc` count from 1 to 2, yet does NOT match
    // expected replacement `"abc"` and must NOT report Applied (even after
    // an uncertain write).
    assert_eq!(
        Sim::new(Some("old abc"), "abc")
            .selection(0, 7)
            .unconfirmed()
            .reads(&[Some("new abc abc")])
            .outcome(),
        ChangedOther
    );
    // Known caret `(0, 0)` in `"old"` inserting `"abc"` expects `"abcold"`,
    // so unrelated readback `"old abc"` must NOT report Applied.
    assert_eq!(
        Sim::new(Some("old"), "abc")
            .selection(0, 0)
            .reads(&[Some("old abc")])
            .outcome(),
        ChangedOther
    );
    // Known caret `(0, 0)` in `"old"` inserting `"abc"` -> `"abcold"` succeeds.
    assert_eq!(
        Sim::new(Some("old"), "abc")
            .selection(0, 0)
            .reads(&[Some("abcold")])
            .outcome(),
        Applied
    );
}

#[test]
fn an_identity_replacement_applies_or_stays_uncertain() {
    // Replacing selected `"abc"` `(0, 3)` with identical `"abc"`:
    // confirmed write reports `Applied` (never `Unchanged` advising retype),
    // uncertain write reports `WriteUncertain` (never `Unchanged` or `Applied`).
    assert_eq!(
        Sim::new(Some("abc"), "abc")
            .selection(0, 3)
            .reads(&[Some("abc")])
            .outcome(),
        Applied
    );
    assert_eq!(
        Sim::new(Some("abc"), "abc")
            .selection(0, 3)
            .unconfirmed()
            .reads(&[Some("abc")])
            .outcome(),
        WriteUncertain
    );
}

#[test]
fn an_exhausted_budget_times_out_and_a_password_fails_with_guidance() {
    // Budget exhausted before any read runs (even when `before` is None)
    // must return TimedOut, NEVER Unchanged recommending retyping.
    let out_no_read = inserted_read(
        &StringRead::NoValue,
        None,
        "hello",
        false,
        true,
        |_| panic!("must not read when budget exhausted"),
        |_| {},
        || INSERT_BUDGET,
        || false,
    );
    assert_eq!(out_no_read, TimedOut);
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
    let res = Sim::new(Some("a"), "b")
        .reads(&[Some("a")])
        .stop_after(1)
        .run();
    assert_eq!(res.outcome, Stopped);
    assert_eq!(res.reads, 1);

    // Takeover occurring during a matching read must report Stopped, not Applied.
    let res = Sim::new(Some("a"), "b")
        .reads(&[Some("ab")])
        .stop_on_read(1)
        .run();
    assert_eq!(res.outcome, Stopped);
    assert_eq!(res.reads, 1);
}
