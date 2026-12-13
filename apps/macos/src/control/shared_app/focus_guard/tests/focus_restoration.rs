use super::*;

#[test]
fn restores_the_user_window_when_readback_confirms() {
    // Case 1: `make_main_if` runs `allowed()` right before write, sees AGENT,
    // writes AXMain to USER, and readback confirms USER -> restored = true.
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || sample(Some(AGENT), false, false),
        |_| WindowPlacement::AgentDisplay,
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |target| target == USER,
    );
    assert_eq!(*wrote.borrow(), vec![USER]);
    assert_eq!(
        out,
        Err(FocusOutcome::Stolen {
            took: AGENT,
            restored: true,
            user_window: USER,
        })
    );
}

#[test]
fn ambiguous_capture_refuses_to_raise_a_stale_window() {
    // Case 1b: Ambiguous capture (`capture_ambiguous == true`) when user
    // input raced capture's live-focus read -> must refuse to raise stale
    // USER (`Unknown`) instead of restoring an abandoned window.
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        true,
        || sample(Some(AGENT), false, false),
        |_| WindowPlacement::AgentDisplay,
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |target| target == USER,
    );
    assert!(wrote.borrow().is_empty());
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
}

#[test]
fn a_modal_that_keeps_focus_fails_the_readback() {
    // Case 2: `make_main_if` writes AXMain, but a modal/sheet keeps focus so
    // readback fails -> restored = false.
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || sample(Some(NEW_DIALOG), false, false),
        |_| WindowPlacement::Unlisted,
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |_| false,
    );
    assert_eq!(*wrote.borrow(), vec![USER]);
    assert_eq!(
        out,
        Err(FocusOutcome::Stolen {
            took: NEW_DIALOG,
            restored: false,
            user_window: USER,
        })
    );
}

#[test]
fn a_user_switch_before_allowed_skips_the_write() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 3: User switches to USER_OTHER during host resolution / App Turn
    // wait before `allowed()` runs -> `AXMain` write MUST NOT run and switch
    // is preserved, returning `Ok(Some(USER_OTHER))`.
    let reads = Cell::new(0);
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || {
            let n = reads.get();
            reads.set(n + 1);
            if n == 0 {
                sample(Some(AGENT), false, false)
            } else {
                sample(Some(USER_OTHER), true, false)
            }
        },
        |w| {
            if w == AGENT {
                WindowPlacement::AgentDisplay
            } else {
                user_std
            }
        },
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |_| true,
    );
    assert_eq!(out, Ok(Some(USER_OTHER)));
    assert!(wrote.borrow().is_empty());
}

#[test]
fn stale_agent_read_during_input_is_resampled() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 3b: Inside `allowed()`, `read_focused()` returns stale AGENT
    // while the user clicks/Cmd+` switches to USER_OTHER during the AX
    // parent walk (`acted_during_read == true`) -> MUST re-sample instead
    // of authorizing raising USER!
    let reads = Cell::new(0);
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || {
            let n = reads.get();
            reads.set(n + 1);
            match n {
                0 => sample(Some(AGENT), false, false),     // initial check
                1 => sample(Some(AGENT), true, true),       // user switched during AX walk
                _ => sample(Some(USER_OTHER), true, false), // re-sample sees USER_OTHER
            }
        },
        |_| user_std,
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |_| true,
    );
    assert_eq!(out, Ok(Some(USER_OTHER)));
    assert!(wrote.borrow().is_empty());
}

#[test]
fn persistent_input_during_agent_reads_refuses_restoration() {
    // Case 3c: Persistent `acted_during_read == true` on known-agent reads
    // -> refuses restoration (`Unknown`) rather than risking a stale write.
    let reads = Cell::new(0);
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || {
            let n = reads.get();
            reads.set(n + 1);
            if n == 0 {
                sample(Some(AGENT), false, false)
            } else {
                sample(Some(AGENT), true, true)
            }
        },
        |_| WindowPlacement::AgentDisplay,
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |_| true,
    );
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
    assert!(wrote.borrow().is_empty());
}

#[test]
fn user_switch_during_a_positive_lookup_aborts_the_write() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 4: User switches away during a positive display lookup inside
    // `allowed()` -> post-lookup re-read aborts write without overwriting.
    let moved_user_win = 15u32;
    let reads = Cell::new(0);
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER, moved_user_win],
        false,
        || {
            let n = reads.get();
            reads.set(n + 1);
            match n {
                0..=2 => sample(Some(moved_user_win), false, false),
                _ => sample(Some(USER_OTHER), true, false),
            }
        },
        |w| {
            if w == moved_user_win {
                WindowPlacement::AgentDisplay
            } else {
                user_std
            }
        },
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |_| true,
    );
    assert_eq!(out, Ok(Some(USER_OTHER)));
    assert!(wrote.borrow().is_empty());
}

#[test]
fn second_theft_during_a_negative_lookup_retargets_the_restore() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 5: Second focus theft to AGENT during a NEGATIVE display lookup
    // for USER_OTHER inside `allowed()` -> aborts raising stale USER,
    // retargets `make_main_if` to USER_OTHER, and restores USER_OTHER!
    let reads = Cell::new(0);
    let wrote = RefCell::new(Vec::new());
    let confirmed_for = Cell::new(0u32);
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || {
            let n = reads.get();
            reads.set(n + 1);
            match n {
                0 => sample(Some(AGENT), false, false),
                1 => sample(Some(USER_OTHER), false, false),
                _ => sample(Some(AGENT), false, false),
            }
        },
        |w| {
            if w == AGENT {
                WindowPlacement::AgentDisplay
            } else {
                user_std
            }
        },
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |target| {
            confirmed_for.set(target);
            true
        },
    );
    assert_eq!(
        *wrote.borrow(),
        vec![USER_OTHER],
        "must NOT raise stale USER after switching to USER_OTHER; must retarget to USER_OTHER"
    );
    assert_eq!(confirmed_for.get(), USER_OTHER);
    assert_eq!(
        out,
        Err(FocusOutcome::Stolen {
            took: AGENT,
            restored: true,
            user_window: USER_OTHER,
        })
    );
}

#[test]
fn theft_during_the_initial_placement_lookup_restores_the_other_window() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 6: Theft occurring during the INITIAL check's placement lookup
    // for USER_OTHER -> post-lookup re-read catches AGENT and restores USER_OTHER!
    let reads = Cell::new(0);
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || {
            let n = reads.get();
            reads.set(n + 1);
            if n == 0 {
                sample(Some(USER_OTHER), false, false)
            } else {
                sample(Some(AGENT), false, false)
            }
        },
        |w| {
            if w == AGENT {
                WindowPlacement::AgentDisplay
            } else {
                user_std
            }
        },
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |target| target == USER_OTHER,
    );
    assert_eq!(*wrote.borrow(), vec![USER_OTHER]);
    assert_eq!(
        out,
        Err(FocusOutcome::Stolen {
            took: AGENT,
            restored: true,
            user_window: USER_OTHER,
        })
    );
}

#[test]
fn input_during_a_new_window_read_is_unknown() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 7a: Input arriving DURING `read_focused()` of a brand-new standard
    // window is ambiguous (Cmd+N vs typing into theft) -> returns Unknown and
    // MUST NOT raise stale USER over a possibly user-opened window.
    // Holds even when `acted_before` is ALSO true (user typed before AND during read).
    for acted_before in [false, true] {
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER],
            false,
            || sample(Some(NEW_DIALOG), acted_before, true),
            |_| user_std,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| target == USER,
        );
        assert!(wrote.borrow().is_empty());
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
    }
}

#[test]
fn new_window_with_unreadable_metadata_after_input_is_unknown() {
    let user_unknown_subrole = WindowPlacement::UserDisplay { standard: None };
    // Case 7a-meta: Cmd+N opens a brand-new window with observed user input,
    // and AX metadata (`AXWindows`/`AXSubrole`) times out (`standard: None`)
    // -> returns Unknown and MUST NOT classify as stolen or raise stale USER.
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER],
        false,
        || sample(Some(NEW_DIALOG), true, false),
        |_| user_unknown_subrole,
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |target| target == USER,
    );
    assert!(wrote.borrow().is_empty());
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
}

#[test]
fn input_after_a_new_window_read_is_unknown() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 7b: Input arriving AFTER `read_focused()` (during placement lookup)
    // of a brand-new standard window cannot distinguish typing into it from
    // a user window switch -> refuses raising stale USER (`Unknown`).
    let user_keyed_during_lookup = Cell::new(false);
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER],
        false,
        || sample(Some(NEW_DIALOG), user_keyed_during_lookup.get(), false),
        |_| {
            user_keyed_during_lookup.set(true);
            user_std
        },
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |target| target == USER,
    );
    assert!(wrote.borrow().is_empty());
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
}

#[test]
fn a_bouncing_dialog_is_still_caught_on_the_final_check() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 7c: Focus briefly bounces NEW_DIALOG -> USER_OTHER -> NEW_DIALOG
    // across the 2 passes of `resolve_focus` -> `known_stolen` persisted in
    // pass 0 catches NEW_DIALOG on the final check and restores USER_OTHER!
    let reads = Cell::new(0);
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || {
            let n = reads.get();
            reads.set(n + 1);
            match n {
                0 => sample(Some(NEW_DIALOG), false, false),
                1 => sample(Some(USER_OTHER), false, false),
                _ => sample(Some(NEW_DIALOG), false, false),
            }
        },
        |_| user_std,
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |target| target == USER_OTHER,
    );
    assert_eq!(*wrote.borrow(), vec![USER_OTHER]);
    assert_eq!(
        out,
        Err(FocusOutcome::Stolen {
            took: NEW_DIALOG,
            restored: true,
            user_window: USER_OTHER,
        })
    );
}

#[test]
fn two_stolen_windows_are_both_remembered() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 7d: Focus bounces across TWO newly discovered stolen windows
    // NEW_DIALOG -> NEW_DIALOG_2 -> NEW_DIALOG -> `known_stolen` retains
    // BOTH so the second theft does not erase the first before the final check.
    let reads = Cell::new(0);
    let wrote = RefCell::new(Vec::new());
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER],
        false,
        || {
            let n = reads.get();
            reads.set(n + 1);
            match n {
                0 => sample(Some(NEW_DIALOG), false, false),
                1 => sample(Some(NEW_DIALOG_2), false, false),
                _ => sample(Some(NEW_DIALOG), false, false),
            }
        },
        |_| user_std,
        |target, allowed| {
            if allowed() {
                wrote.borrow_mut().push(target);
            }
        },
        |target| target == USER,
    );
    assert_eq!(*wrote.borrow(), vec![USER]);
    assert_eq!(
        out,
        Err(FocusOutcome::Stolen {
            took: NEW_DIALOG,
            restored: true,
            user_window: USER,
        })
    );
}

#[test]
fn a_two_check_watch_follows_the_user_switch() {
    let user_std = WindowPlacement::UserDisplay {
        standard: Some(true),
    };
    // Case 8: Two-check watch sequence: Check 1 sees user switch USER -> USER_OTHER
    // and returns `Ok(Some(USER_OTHER))`; Check 2 uses updated target USER_OTHER.
    // Because user input happened since capture (`acted_before: true`), an
    // earlier second switch or shortcut may still be in flight, so Check 2
    // refuses raising USER_OTHER (`Unknown`) rather than risking a stale raise.
    let mut target_user = USER;
    let out1 = check_and_restore_with(
        target_user,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || sample(Some(USER_OTHER), true, false),
        |_| user_std,
        |_, _| panic!("should not restore on user switch"),
        |_| false,
    );
    assert_eq!(out1, Ok(Some(USER_OTHER)));
    if let Ok(Some(next)) = out1 {
        target_user = next;
    }
    assert_eq!(target_user, USER_OTHER);
    let restored_target = Cell::new(0u32);
    let out2 = check_and_restore_with(
        target_user,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || sample(Some(AGENT), true, false),
        |_| WindowPlacement::AgentDisplay,
        |target, allowed| {
            if allowed() {
                restored_target.set(target);
            }
        },
        |target| target == USER_OTHER,
    );
    assert_eq!(restored_target.get(), 0);
    assert_eq!(
        out2,
        Err(FocusOutcome::Unknown {
            user_window: USER_OTHER,
        })
    );
}

#[test]
fn unknown_focus_does_not_call_make_main_if() {
    // Case 9: Unknown focus -> Err(Unknown) and `make_main_if` is NOT called.
    let called = Cell::new(false);
    let out = check_and_restore_with(
        USER,
        AGENT,
        None,
        &[USER, USER_OTHER],
        false,
        || sample(None, false, false),
        |_| WindowPlacement::Unlisted,
        |_, _| called.set(true),
        |_| true,
    );
    assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
    assert!(!called.get());
}
