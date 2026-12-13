mod focus_history;
mod focus_overlap;
mod focus_restoration;

use super::super::actions_keys::finish_tab_with;
use super::{
    FocusOutcome, FocusStatus, FocusedSample, UserActivity, WindowPlacement,
    check_and_restore_with, check_and_restore_with_history, check_around, classify_focus,
    focus_stolen_message, focus_unknown_message,
};
use crate::mac::shared_app::WriteError;
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

/// Runs a future that never waits on anything but itself.
fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

const USER: u32 = 10;
const USER_OTHER: u32 = 11;
const AGENT: u32 = 20;
const AGENT_HOST: u32 = 21;
const NEW_DIALOG: u32 = 30;
const NEW_DIALOG_2: u32 = 31;

fn sample(window: Option<u32>, acted_before: bool, acted_during_read: bool) -> FocusedSample {
    FocusedSample {
        window,
        acted_before,
        acted_during_read,
        acted_since_prev: false,
    }
}

#[test]
fn classify_focus_keeps_the_user_window_and_follows_a_switch() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(USER),
            true,
            user_std,
            UserActivity::IdleThroughout
        ),
        FocusStatus::Kept
    );
    // Unknown focus (AX timeout / unresolved sheet) is Unknown, never Kept.
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            None,
            false,
            WindowPlacement::Unlisted,
            UserActivity::IdleThroughout
        ),
        FocusStatus::Unknown
    );
    // Switch to an existing window of the user's on their screen -> UserSwitched(id).
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(USER_OTHER),
            true,
            user_std,
            UserActivity::IdleThroughout
        ),
        FocusStatus::UserSwitched(USER_OTHER)
    );
}

#[test]
fn classify_focus_is_unknown_for_new_windows_after_input() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    let user_unknown_subrole = WindowPlacement::UserDisplay { standard: None };
    // User acted before read and a brand-new standard window appeared on their display ->
    // Unknown (ambiguous between user's Cmd+N and a delayed agent-opened standard window
    // coinciding with earlier typing/clicking; never adopts silently and never raises stale USER).
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            false,
            user_std,
            UserActivity::ActedBefore
        ),
        FocusStatus::Unknown
    );
    // User acted DURING read for a brand-new standard window -> Unknown (ambiguous between Cmd+N and typing into theft).
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            false,
            user_std,
            UserActivity::ActedDuringRead
        ),
        FocusStatus::Unknown
    );
    // AX metadata timeout (`standard: None`) on a brand-new window when user acted -> Unknown (never raises stale focus).
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            false,
            user_unknown_subrole,
            UserActivity::ActedBefore
        ),
        FocusStatus::Unknown
    );
    // AX metadata timeout (`standard: None`) while user was completely idle -> Stolen.
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            false,
            user_unknown_subrole,
            UserActivity::IdleThroughout
        ),
        FocusStatus::Stolen(NEW_DIALOG)
    );
    // Brand-new standard window on User Display while user did NOT act -> Stolen.
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            false,
            user_std,
            UserActivity::IdleThroughout
        ),
        FocusStatus::Stolen(NEW_DIALOG)
    );
}

#[test]
fn classify_focus_calls_dialogs_and_agent_windows_stolen() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    let user_dialog = WindowPlacement::UserDisplay {
        standard: Some(false),
    };
    // Brand-new modal dialog/sheet on User Display even if user acted -> Stolen.
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            false,
            user_dialog,
            UserActivity::ActedBefore
        ),
        FocusStatus::Stolen(NEW_DIALOG)
    );
    // Brand-new unlisted dialog/sheet when user stayed idle -> Stolen;
    // when user acted before/during read (bounds may not be exposed yet) -> Unknown.
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            false,
            WindowPlacement::Unlisted,
            UserActivity::IdleThroughout
        ),
        FocusStatus::Stolen(NEW_DIALOG)
    );
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            false,
            WindowPlacement::Unlisted,
            UserActivity::ActedBefore
        ),
        FocusStatus::Unknown
    );
    // Moved to the agent's window -> Stolen.
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(AGENT),
            false,
            WindowPlacement::AgentDisplay,
            UserActivity::ActedBefore
        ),
        FocusStatus::Stolen(AGENT)
    );
    // Moved to the host window of a sheet target -> Stolen.
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            Some(AGENT_HOST),
            Some(AGENT_HOST),
            true,
            user_std,
            UserActivity::ActedBefore
        ),
        FocusStatus::Stolen(AGENT_HOST)
    );
    // Moved to another Agent Display window -> Stolen.
    assert_eq!(
        classify_focus(
            USER,
            AGENT,
            None,
            Some(NEW_DIALOG),
            true,
            WindowPlacement::AgentDisplay,
            UserActivity::ActedBefore
        ),
        FocusStatus::Stolen(NEW_DIALOG)
    );
}

#[test]
fn the_message_says_gave_it_back_only_when_it_did() {
    let ok = focus_stolen_message("The key Return", "Dia", "\"A\"", "your window \"B\"", true);
    assert!(ok.contains("so Agent Screen gave it back to \"A\""));
    assert!(!ok.contains("could not"));
    let failed = focus_stolen_message("The key Return", "Dia", "\"A\"", "your window \"B\"", false);
    assert!(failed.contains("could not give focus back to \"A\""));
    assert!(!failed.contains("gave it back"));
    assert!(failed.ends_with("Take a screenshot before you go on."));
    let unknown = focus_unknown_message("The key Return", "Dia", "\"A\"");
    assert!(unknown.contains("could not verify"));
    assert!(!unknown.contains("gave it back"));
}

#[test]
fn theft_right_after_the_action_aborts_before_the_watch_runs() {
    let checks = Cell::new(0);
    let watched = Cell::new(false);
    let out: Result<Option<u8>, &str> = block_on(check_around(
        || {
            checks.set(checks.get() + 1);
            async { Err("stolen") }
        },
        Some(async {
            watched.set(true);
            7
        }),
    ));
    assert_eq!(out, Err("stolen"));
    assert_eq!(checks.get(), 1);
    assert!(!watched.get());
}

#[test]
fn focus_is_checked_before_and_after_a_watch() {
    let log = RefCell::new(Vec::new());
    let out: Result<Option<u8>, &str> = block_on(check_around(
        || {
            log.borrow_mut().push("check");
            async { Ok(()) }
        },
        Some(async {
            log.borrow_mut().push("watch");
            7
        }),
    ));
    assert_eq!(out, Ok(Some(7)));
    assert_eq!(*log.borrow(), ["check", "watch", "check"]);
}

#[test]
fn theft_during_the_watch_is_caught_after_it() {
    let checks = Cell::new(0);
    let out: Result<Option<u8>, &str> = block_on(check_around(
        || {
            checks.set(checks.get() + 1);
            let second = checks.get() == 2;
            async move { if second { Err("stolen") } else { Ok(()) } }
        },
        Some(async { 7 }),
    ));
    assert_eq!(out, Err("stolen"));
}

#[test]
fn without_a_watch_focus_is_checked_once() {
    let checks = Cell::new(0);
    let out: Result<Option<u8>, &str> = block_on(check_around(
        || {
            checks.set(checks.get() + 1);
            async { Ok(()) }
        },
        None::<std::future::Ready<u8>>,
    ));
    assert_eq!(out, Ok(None));
    assert_eq!(checks.get(), 1);
}

#[test]
fn an_unverified_focus_is_refused_without_blaming_the_user() {
    let unknown = super::super::unknown_focus(
        crate::model::WindowTarget {
            pid: 0,
            window_id: 0,
        },
        "Dia",
    )
    .message;
    assert!(unknown.contains("Accessibility could not verify"));
    assert!(unknown.contains("User idleness does not make this routing safe"));
    assert!(!unknown.contains("user is working"));
}

#[test]
fn unresolved_capture_retry_keeps_ambiguity_and_preserves_prior_user_window() {
    // Retry fails (`None`) without new input: ambiguity MUST stay true so
    // stale fallback A is never raised.
    assert_eq!(
        super::resolve_capture_live((Some(10), true), Some((None, false)), 10),
        (10, true)
    );
    // Unreadable initial live focus read keeps fallback and stays ambiguous.
    assert_eq!(
        super::resolve_capture_live((None, false), None, 20),
        (20, true)
    );
    // Clean retry resolving B clears ambiguity and adopts B.
    assert_eq!(
        super::resolve_capture_live((Some(10), true), Some((Some(20), false)), 10),
        (20, false)
    );
}

#[test]
fn tab_checks_focus_after_reading_the_focused_frame() {
    // 16. `tab` checks focus again AFTER reading the focused element's frame
    // so async focus theft during `ax::frame` is never reported as success.
    let frame_read = Cell::new(false);
    let focus_checked = Cell::new(false);
    let got: Result<Result<(f64, f64), WriteError>, &str> = finish_tab_with(
        &|| false,
        || {
            assert!(!focus_checked.get());
            frame_read.set(true);
            (12.0, 34.0)
        },
        || {
            assert!(frame_read.get(), "check_focus must run after ax::frame");
            focus_checked.set(true);
            Err("stolen-during-frame-read")
        },
    );
    assert!(frame_read.get());
    assert!(focus_checked.get());
    assert_eq!(got, Err("stolen-during-frame-read"));
}
