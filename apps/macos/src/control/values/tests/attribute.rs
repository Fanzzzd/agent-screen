use super::{
    APPLY, Confirm, Duration, Fake, MIN_READ_BUDGET, READ_SLICE, Set, VecDeque, run, unless_stopped,
};

#[test]
fn a_combo_is_set_read_confirmed_and_read_again() {
    let mut fake = Fake::new("AXComboBox");
    run(&mut fake, "Cherry").unwrap();
    assert_eq!(
        fake.trace,
        ["role", "set", "read", "confirm", "pause", "read"]
    );
}

#[test]
fn a_combo_that_did_not_take_the_value_is_not_confirmed() {
    for shown in [None, Some("Apple")] {
        let mut fake = Fake::new("AXComboBox");
        fake.reads = VecDeque::from([shown]);
        assert!(run(&mut fake, "Cherry").is_err());
        assert!(!fake.trace.contains(&"confirm"));
    }
}

#[test]
fn a_rejected_combo_commit_names_what_it_shows() {
    let mut fake = Fake::new("AXComboBox");
    fake.reads = VecDeque::from([Some("Cherry"), Some("Blue")]);
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(error.message.contains("Blue"), "{}", error.message);
}

#[test]
fn a_combo_without_axconfirm_says_no_option_is_chosen() {
    let mut fake = Fake::new("AXComboBox");
    fake.confirm = Confirm::Unsupported;
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(error.message.contains("no option of its list is chosen"));
    assert_eq!(fake.trace, ["role", "set", "read", "confirm"]);
}

#[test]
fn a_refused_confirm_says_the_value_may_not_be_committed() {
    let mut fake = Fake::new("AXComboBox");
    fake.confirm = Confirm::Refused;
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(error.message.contains("may not have committed"));
    assert!(!fake.trace.contains(&"pause"));
}

#[test]
fn a_takeover_during_the_write_stops_the_combo_before_axconfirm() {
    let mut fake = Fake::new("AXComboBox");
    fake.stop_at = Some("set");
    assert_eq!(run(&mut fake, "Cherry").unwrap_err().code, "takeover");
    assert_eq!(fake.trace, ["role", "set"]);
}

#[test]
fn a_takeover_inside_the_confirm_job_sends_no_axconfirm() {
    let mut fake = Fake::new("AXComboBox");
    fake.stop_at = Some("confirm");
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert_eq!(error.code, "takeover");
    assert!(!fake.trace.contains(&"pause"));
}

#[test]
fn a_value_that_landed_despite_an_error_is_a_success() {
    let mut fake = Fake::new("AXTextField");
    fake.set = Set::Refused;
    run(&mut fake, "Cherry").unwrap();
}

#[test]
fn a_refused_value_that_did_not_land_says_it_may_still_change() {
    let mut fake = Fake::new("AXTextField");
    fake.set = Set::Refused;
    fake.reads = VecDeque::from([Some("")]);
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(
        error.message.contains("may still change"),
        "{}",
        error.message
    );
}

#[test]
fn a_field_that_cannot_be_set_is_left_alone() {
    let mut fake = Fake::new("AXStaticText");
    fake.set = Set::NotSettable;
    let error = run(&mut fake, "Cherry").unwrap_err();
    assert!(error.message.contains("nothing was sent"));
    assert_eq!(fake.trace, ["role", "set"]);
}

#[test]
fn an_unreadable_field_counts_as_set() {
    let mut fake = Fake::new("AXTextArea");
    fake.reads = VecDeque::from([None]);
    run(&mut fake, "Cherry").unwrap();
}

#[test]
fn a_stop_after_the_check_keeps_the_job_from_acting() {
    let stopped = std::cell::Cell::new(false);
    let acted = std::cell::Cell::new(false);
    stopped.set(true);
    assert!(unless_stopped(|| stopped.get(), || acted.set(true)).is_none());
    assert!(!acted.get());
}

pub(super) fn field(reads: &[Option<&'static str>]) -> Fake {
    let mut fake = Fake::new("AXTextField");
    fake.reads = reads.iter().copied().collect();
    fake
}

fn reads(fake: &Fake) -> usize {
    fake.trace.iter().filter(|s| **s == "read").count()
}

#[test]
fn a_value_the_app_applies_late_is_waited_for() {
    let mut fake = field(&[Some("old"), Some("old"), Some("new")]);
    run(&mut fake, "new").unwrap();
    assert_eq!(reads(&fake), 3);
}

#[test]
fn a_value_shown_at_once_is_read_once() {
    let mut fake = field(&[Some("new")]);
    run(&mut fake, "new").unwrap();
    assert_eq!(fake.trace, ["role", "set", "read"]);
}

#[test]
fn a_takeover_during_the_wait_ends_it() {
    let mut fake = field(&[Some("old")]);
    fake.stop_at = Some("pause");
    let error = run(&mut fake, "new").unwrap_err();
    assert!(error.message.contains("took over"), "{}", error.message);
    assert_eq!(reads(&fake), 1);
}

#[test]
fn a_password_field_trusts_sent_and_fails_on_refused_without_mask_match() {
    let mut fake = field(&[Some("\u{2022}\u{2022}\u{2022}\u{2022}")]);
    fake.role = Some("AXTextField"); // e.g. web input with AXSecureTextField subrole
    fake.secure = true;
    run(&mut fake, "hunter2").unwrap();
    assert_eq!(reads(&fake), 0);

    // Even if the requested value equals the old mask, `Set::Refused` must fail.
    let mut fake = field(&[Some("\u{2022}\u{2022}\u{2022}\u{2022}")]);
    fake.secure = true;
    fake.set = Set::Refused;
    let err = run(&mut fake, "\u{2022}\u{2022}\u{2022}\u{2022}").unwrap_err();
    assert!(err.message.contains("refused"), "{}", err.message);
    assert_eq!(reads(&fake), 0);
}

#[test]
fn a_takeover_during_a_matching_read_still_reports_takeover() {
    let mut fake = field(&[Some("new")]);
    fake.stop_at = Some("read");
    let err = run(&mut fake, "new").unwrap_err();
    assert!(err.message.contains("took over"), "{}", err.message);
}

#[test]
fn a_timeout_none_after_an_observed_mismatch_never_succeeds() {
    let mut fake = field(&[Some("old"), None]);
    let err = run(&mut fake, "new").unwrap_err();
    assert!(err.message.contains("no readable value"), "{}", err.message);
}

#[test]
fn slow_ax_reads_stay_strictly_within_set_value_budget() {
    // A 150 ms AX read (slower than READ_SLICE 100 ms) stays in flight and
    // succeeds on attempt #1 instead of timing out every 100 ms!
    let mut fake = field(&[Some("new")]);
    fake.read_cost = Duration::from_millis(150);
    run(&mut fake, "new").unwrap();
    assert_eq!(reads(&fake), 1);
    assert_eq!(fake.clock, Duration::from_millis(150));
    assert_eq!(fake.read_budgets, vec![APPLY]);

    // 550 ms reads that never change stay strictly within APPLY (1200 ms)
    // and pass the full remaining budget to each in-flight read.
    let mut fake = field(&[Some("old")]);
    fake.read_cost = Duration::from_millis(550);
    let err = run(&mut fake, "new").unwrap_err();
    assert!(err.message.contains("no readable value"), "{}", err.message);
    assert_eq!(reads(&fake), 3);
    assert!(
        fake.clock <= APPLY,
        "elapsed {:?} > {:?}",
        fake.clock,
        APPLY
    );
    assert_eq!(
        fake.read_budgets,
        vec![
            Duration::from_millis(1200),
            Duration::from_millis(610),
            Duration::from_millis(20),
        ]
    );
    assert!(fake.read_budgets.iter().all(|&b| b >= MIN_READ_BUDGET));

    // Takeover during a 550 ms hung read STILL interrupts within ONE
    // READ_SLICE (100 ms), NOT the full 1200 ms settle budget.
    let mut fake = field(&[Some("old")]);
    fake.read_cost = Duration::from_millis(550);
    fake.stop_at = Some("read");
    let err = run(&mut fake, "new").unwrap_err();
    assert!(err.message.contains("took over"), "{}", err.message);
    assert_eq!(reads(&fake), 1);
    assert_eq!(fake.clock, READ_SLICE);

    // First-read timeout / timer expiry (Unavailable) MUST fail even though
    // `sent == true` and no readable value was ever seen.
    let mut fake = field(&[Some("old")]);
    fake.hop_delay = APPLY;
    let err = run(&mut fake, "new").unwrap_err();
    assert!(err.message.contains("no readable value"), "{}", err.message);
    assert!(fake.read_budgets.is_empty());
}

#[test]
fn a_plain_field_that_never_changes_fails_after_the_wait() {
    let mut fake = field(&[Some("old")]);
    let error = run(&mut fake, "new").unwrap_err();
    assert!(error.message.contains("shows \"old\""), "{}", error.message);
    assert!(reads(&fake) > 2);
}

#[test]
fn a_refused_value_that_lands_late_is_accepted() {
    let mut fake = field(&[Some("old"), Some("new")]);
    fake.set = Set::Refused;
    run(&mut fake, "new").unwrap();
    let mut fake = field(&[Some("old")]);
    fake.set = Set::Refused;
    let error = run(&mut fake, "new").unwrap_err();
    assert!(error.message.contains("refused"), "{}", error.message);
}

#[test]
fn plain_field_matches_crlf_and_cr_line_endings() {
    for stored in ["line1\r\nline2", "line1\rline2"] {
        let mut fake = field(&[Some("old"), Some(stored)]);
        run(&mut fake, "line1\nline2").unwrap();
    }
}

#[test]
fn a_plain_text_field_returns_no_note() {
    let mut fake = field(&[Some("report")]);
    assert_eq!(run(&mut fake, "report").unwrap(), None);
    assert_eq!(fake.trace, ["role", "set", "read"]);
}

#[test]
fn a_search_field_writes_without_confirm_and_returns_a_note() {
    for (role, subrole) in [
        ("AXTextField", Some("AXSearchField")),
        ("AXSearchField", None),
    ] {
        let mut fake = Fake::new(role);
        fake.subrole = subrole;
        fake.reads = VecDeque::from([Some("invoice")]);
        let note = run(&mut fake, "invoice")
            .unwrap()
            .expect("search field set_value should return a note");
        assert!(
            note.contains("may not start filtering until they receive keyboard input"),
            "{note}"
        );
        assert!(note.contains("Return"), "{note}");
        assert_eq!(fake.trace, ["role", "set", "read"]);
        assert!(!fake.trace.contains(&"confirm"));
    }
}

#[test]
fn clearing_a_search_field_returns_no_note() {
    let mut fake = Fake::new("AXTextField");
    fake.subrole = Some("AXSearchField");
    fake.reads = VecDeque::from([Some("")]);
    assert_eq!(run(&mut fake, "").unwrap(), None);
    assert_eq!(fake.trace, ["role", "set", "read"]);
}

#[test]
fn a_failed_search_field_write_returns_an_error_without_confirm() {
    let mut fake = Fake::new("AXTextField");
    fake.subrole = Some("AXSearchField");
    fake.set = Set::NotSettable;
    assert!(run(&mut fake, "invoice").is_err());
    assert_eq!(fake.trace, ["role", "set"]);
}
