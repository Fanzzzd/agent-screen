use super::WriteError;
use super::edits::{finish_insert_with, handle_write_result_with, poll_after_write_with};
use crate::mac::ax;
use objc2_application_services::AXError;
use std::cell::Cell;
use std::time::Duration;

#[test]
fn focus_theft_immediately_after_write_aborts_before_any_poll_or_sleep() {
    let checks = Cell::new(0);
    let polls = Cell::new(0);
    let sleeps = Cell::new(0);
    let got: Result<Result<(), WriteError>, &str> = poll_after_write_with(
        &|| false,
        || {
            checks.set(checks.get() + 1);
            Err("stolen")
        },
        || {
            polls.set(polls.get() + 1);
            None
        },
        |_| sleeps.set(sleeps.get() + 1),
        || Duration::ZERO,
        Duration::from_millis(1500),
        || "timed out".into(),
    );
    assert_eq!(got, Err("stolen"));
    assert_eq!(checks.get(), 1);
    assert_eq!(polls.get(), 0);
    assert_eq!(sleeps.get(), 0);
}

#[test]
fn poll_timeout_still_checks_focus_and_returns_unverified() {
    let checks = Cell::new(0);
    let ticks = Cell::new(0u64);
    let got: Result<Result<(), WriteError>, &str> = poll_after_write_with(
        &|| false,
        || {
            checks.set(checks.get() + 1);
            Ok(())
        },
        || None,
        |_| ticks.set(ticks.get() + 1),
        || Duration::from_millis(ticks.get() * 500),
        Duration::from_millis(1500),
        || "timed out".into(),
    );
    assert_eq!(got, Ok(Err(WriteError::Unverified("timed out".into()))));
    assert_eq!(checks.get(), 2);

    // And if focus was stolen by the time polling timed out, theft wins.
    let checks = Cell::new(0);
    let ticks = Cell::new(0u64);
    let got: Result<Result<(), WriteError>, &str> = poll_after_write_with(
        &|| false,
        || {
            let n = checks.get() + 1;
            checks.set(n);
            if n == 2 { Err("stolen") } else { Ok(()) }
        },
        || None,
        |_| ticks.set(ticks.get() + 1),
        || Duration::from_millis(ticks.get() * 500),
        Duration::from_millis(1500),
        || "timed out".into(),
    );
    assert_eq!(got, Err("stolen"));
}

#[test]
fn unsure_ax_write_checks_focus_immediately_and_returns_unverified_not_refused() {
    // Timed-out / CannotComplete write that did NOT steal focus -> Unverified (never Refused/replayed).
    let checks = Cell::new(0);
    let done_ran = Cell::new(false);
    let got: Result<Result<(), WriteError>, &str> = handle_write_result_with(
        Some(ax::Action::Unsure(AXError::CannotComplete)),
        &|| false,
        || {
            checks.set(checks.get() + 1);
            Ok(())
        },
        || "refused".into(),
        |e| format!("unsure {e:?}"),
        |_| {
            done_ran.set(true);
            Ok(Ok(()))
        },
    );
    assert_eq!(checks.get(), 1);
    assert!(!done_ran.get());
    assert!(matches!(got, Ok(Err(WriteError::Unverified(_)))));

    // Timed-out write that DID steal focus -> returns focus theft error immediately.
    let got: Result<Result<(), WriteError>, &str> = handle_write_result_with(
        Some(ax::Action::Unsure(AXError::CannotComplete)),
        &|| false,
        || Err("stolen"),
        || "refused".into(),
        |e| format!("unsure {e:?}"),
        |_| Ok(Ok(())),
    );
    assert_eq!(got, Err("stolen"));

    // Definite refusal (NotTaken) -> Refused without running poll or check_focus.
    let checks = Cell::new(0);
    let got: Result<Result<(), WriteError>, &str> = handle_write_result_with(
        Some(ax::Action::NotTaken),
        &|| false,
        || {
            checks.set(checks.get() + 1);
            Ok(())
        },
        || "refused".into(),
        |e| format!("unsure {e:?}"),
        |_| Ok(Ok(())),
    );
    assert_eq!(checks.get(), 0);
    assert_eq!(got, Ok(Err(WriteError::Refused("refused".into()))));

    // Takeover abort (None + stopped) -> Stopped without calling check_focus.
    let checks = Cell::new(0);
    let got: Result<Result<(), WriteError>, &str> = handle_write_result_with(
        None,
        &|| true,
        || {
            checks.set(checks.get() + 1);
            Ok(())
        },
        || "refused".into(),
        |e| format!("unsure {e:?}"),
        |_| Ok(Ok(())),
    );
    assert_eq!(checks.get(), 0);
    assert_eq!(got, Ok(Err(WriteError::Stopped)));
}

#[test]
fn insert_checks_focus_again_after_final_ax_value_readback() {
    let checks = Cell::new(0);
    let read_ran = Cell::new(false);
    let got: Result<Result<super::Selection, WriteError>, &str> = finish_insert_with(
        &|| false,
        || Some(true),
        || {
            assert_eq!(
                checks.get(),
                1,
                "must check focus immediately after caret write"
            );
            read_ran.set(true);
            "hello".to_string()
        },
        || {
            let n = checks.get() + 1;
            checks.set(n);
            if n == 2 {
                Err("stolen-during-final-read")
            } else {
                Ok(())
            }
        },
        5,
    );
    assert!(read_ran.get());
    assert_eq!(checks.get(), 2);
    assert_eq!(got, Err("stolen-during-final-read"));
}
