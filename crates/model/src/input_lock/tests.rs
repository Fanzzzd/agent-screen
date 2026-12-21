use super::*;

const PERIOD_KEYCODE: u16 = 47;
const R_CMD: u16 = 54;
const L_CMD: u16 = 55;
const L_SHIFT: u16 = 56;
const CAPS_LOCK: u16 = 57;
const L_OPT: u16 = 58;
const L_CTRL: u16 = 59;
const R_SHIFT: u16 = 60;
const FN_KEY: u16 = 63;

fn mod_ev(mods: Modifiers, keycode: Option<u16>, pressed: Option<bool>) -> LockEvent {
    LockEvent::Modifiers {
        mods,
        keycode,
        pressed,
    }
}

#[test]
fn tagged_events_always_pass_even_past_expiry() {
    let mut lock = InputLock::new(100, 1_000, 0, Modifiers::empty());
    assert_eq!(lock.see(LockEvent::Ours, 200), LockAction::Pass);
    assert_eq!(lock.see(LockEvent::Ours, 5_000), LockAction::Pass);
    assert_eq!(lock.swallowed_events(), 0);
}

#[test]
fn in_lock_user_input_is_swallowed_and_paired_releases_are_discarded() {
    let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock.see(LockEvent::PointerOrScroll, 120),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(
            LockEvent::KeyDown {
                keycode: 0,
                mods: Modifiers::empty(),
                is_repeat: false,
            },
            130
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(LockEvent::KeyUp { keycode: 0 }, 140),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(LockEvent::MouseDown { slot: 0 }, 150),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(LockEvent::MouseUp { slot: 0 }, 160),
        LockAction::Swallow
    );
    assert_eq!(lock.swallowed_events(), 5);
    assert_eq!(lock.swallowed_key_downs(), 1);
}

#[test]
fn prelock_key_button_and_modifier_releases_pass_safely() {
    let mut lock = InputLock::new(
        100,
        MAX_LOCK_MS,
        1 << 0,
        Modifiers::SHIFT | Modifiers::COMMAND,
    );
    assert_eq!(
        lock.see(LockEvent::KeyUp { keycode: 12 }, 150),
        LockAction::Pass
    );
    assert_eq!(
        lock.see(LockEvent::MouseUp { slot: 0 }, 160),
        LockAction::PassMouseUpAtSaved
    );
    assert_eq!(
        lock.see(LockEvent::MouseUp { slot: 0 }, 165),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(
            mod_ev(
                Modifiers::SHIFT | Modifiers::COMMAND | Modifiers::OPTION,
                Some(L_OPT),
                Some(true),
            ),
            170
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(
            mod_ev(
                Modifiers::COMMAND | Modifiers::OPTION,
                Some(L_SHIFT),
                Some(false),
            ),
            180
        ),
        LockAction::PassModifiers(Modifiers::COMMAND)
    );
    assert_eq!(
        lock.see(mod_ev(Modifiers::OPTION, Some(L_CMD), Some(false)), 190),
        LockAction::PassModifiers(Modifiers::empty())
    );
    assert_eq!(
        lock.see(mod_ev(Modifiers::empty(), Some(L_OPT), Some(false)), 200),
        LockAction::Swallow
    );
}

#[test]
fn left_and_right_same_modifier_in_lock_clears_held_mods_and_stays_swallowed() {
    let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock.see(mod_ev(Modifiers::CONTROL, Some(L_CTRL), Some(true)), 110),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(
            mod_ev(
                Modifiers::CONTROL | Modifiers::OPTION,
                Some(L_OPT),
                Some(true),
            ),
            115
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(mod_ev(Modifiers::STOP_CHORD, Some(L_CMD), Some(true)), 120),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(mod_ev(Modifiers::STOP_CHORD, Some(R_CMD), Some(true)), 125),
        LockAction::Swallow
    );
    assert_eq!(lock.held_mods(), Modifiers::STOP_CHORD);
    // Releasing Left Command while Right Command stays down keeps COMMAND and stays swallowed.
    assert_eq!(
        lock.see(mod_ev(Modifiers::STOP_CHORD, Some(L_CMD), Some(false)), 130),
        LockAction::Swallow
    );
    // Releasing Right Command clears COMMAND cleanly and stays swallowed.
    let ctrl_opt = Modifiers::CONTROL | Modifiers::OPTION;
    assert_eq!(
        lock.see(mod_ev(ctrl_opt, Some(R_CMD), Some(false)), 140),
        LockAction::Swallow
    );
    assert_eq!(lock.held_mods(), ctrl_opt);
    assert_eq!(
        lock.see(
            LockEvent::KeyDown {
                keycode: PERIOD_KEYCODE,
                mods: ctrl_opt,
                is_repeat: false,
            },
            150
        ),
        LockAction::Swallow
    );
}

#[test]
fn stop_chord_unlocks_immediately_by_event_flags_or_tracked_modifiers() {
    let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock.see(
            LockEvent::KeyDown {
                keycode: PERIOD_KEYCODE,
                mods: Modifiers::STOP_CHORD,
                is_repeat: false,
            },
            200
        ),
        LockAction::UnlockStopChord
    );

    let mut lock2 = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock2.see(mod_ev(Modifiers::CONTROL, Some(L_CTRL), Some(true)), 120),
        LockAction::Swallow
    );
    assert_eq!(
        lock2.see(
            mod_ev(
                Modifiers::CONTROL | Modifiers::OPTION,
                Some(L_OPT),
                Some(true),
            ),
            130
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock2.see(mod_ev(Modifiers::STOP_CHORD, Some(L_CMD), Some(true)), 140),
        LockAction::Swallow
    );
    assert_eq!(
        lock2.see(
            LockEvent::KeyDown {
                keycode: PERIOD_KEYCODE,
                mods: Modifiers::empty(),
                is_repeat: false,
            },
            150
        ),
        LockAction::UnlockStopChord
    );
}

#[test]
fn dead_man_timeout_clamps_to_max_lock_and_unlocks_at_deadline() {
    let mut lock = InputLock::new(1_000, 99_999, 0, Modifiers::empty());
    assert_eq!(lock.deadline_ms(), 1_000 + MAX_LOCK_MS);
    assert!(!lock.expired(1_000 + MAX_LOCK_MS - 1));
    assert!(lock.expired(1_000 + MAX_LOCK_MS));
    assert_eq!(
        lock.see(LockEvent::PointerOrScroll, 1_000 + MAX_LOCK_MS - 1),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(LockEvent::PointerOrScroll, 1_000 + MAX_LOCK_MS),
        LockAction::UnlockExpired(ExpiryEvent::Swallow)
    );
}

#[test]
fn prelock_autorepeat_does_not_swallow_eventual_key_up_during_or_at_expiry() {
    let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock.see(
            LockEvent::KeyDown {
                keycode: 12,
                mods: Modifiers::empty(),
                is_repeat: true,
            },
            200
        ),
        LockAction::Swallow
    );
    assert_eq!(lock.swallowed_key_downs(), 0);
    assert_eq!(
        lock.see(LockEvent::KeyUp { keycode: 12 }, 300),
        LockAction::Pass
    );

    let mut lock_exp = InputLock::new(100, 500, 1 << 0, Modifiers::SHIFT);
    assert_eq!(
        lock_exp.see(
            LockEvent::KeyDown {
                keycode: 12,
                mods: Modifiers::empty(),
                is_repeat: true,
            },
            200
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock_exp.see(LockEvent::KeyUp { keycode: 12 }, 600),
        LockAction::UnlockExpired(ExpiryEvent::Pass)
    );
    assert_eq!(
        lock_exp.see(LockEvent::MouseUp { slot: 0 }, 600),
        LockAction::UnlockExpired(ExpiryEvent::PassMouseUpAtSaved)
    );
    assert_eq!(
        lock_exp.see(mod_ev(Modifiers::empty(), Some(L_SHIFT), Some(false)), 600),
        LockAction::UnlockExpired(ExpiryEvent::PassModifiers(Modifiers::empty()))
    );
}

#[test]
fn press_between_snapshot_and_tap_enable_still_releases_cleanly() {
    let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock.see(LockEvent::MouseUp { slot: 0 }, 120),
        LockAction::PassMouseUpAtSaved
    );
    assert_eq!(
        lock.see(LockEvent::MouseUp { slot: 0 }, 125),
        LockAction::Swallow
    );

    // Pre-tap Shift held while Command pressed in-lock -> Shift discovered as pre-lock.
    assert_eq!(
        lock.see(
            mod_ev(
                Modifiers::SHIFT | Modifiers::COMMAND,
                Some(L_CMD),
                Some(true)
            ),
            130
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(mod_ev(Modifiers::COMMAND, Some(L_SHIFT), Some(false)), 140),
        LockAction::PassModifiers(Modifiers::empty())
    );
    assert_eq!(
        lock.see(mod_ev(Modifiers::empty(), Some(L_CMD), Some(false)), 150),
        LockAction::Swallow
    );

    // Direct pre-tap Shift release before union_post_enable passes once.
    let mut lock2 = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock2.see(mod_ev(Modifiers::empty(), Some(L_SHIFT), Some(false)), 120),
        LockAction::PassModifiers(Modifiers::empty())
    );
    assert_eq!(
        lock2.see(mod_ev(Modifiers::empty(), Some(L_SHIFT), Some(false)), 125),
        LockAction::Swallow
    );

    // union_post_enable captures pre-tap Shift without misclassifying in-lock Option.
    let mut lock3 = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock3.see(mod_ev(Modifiers::OPTION, Some(L_OPT), Some(true)), 110),
        LockAction::Swallow
    );
    lock3.union_post_enable(
        1 << 1,
        Modifiers::SHIFT | Modifiers::OPTION,
        &[L_SHIFT, L_OPT],
    );
    assert_eq!(
        lock3.see(mod_ev(Modifiers::OPTION, None, None), 120),
        LockAction::PassModifiers(Modifiers::empty())
    );
    assert_eq!(
        lock3.see(mod_ev(Modifiers::empty(), Some(L_OPT), Some(false)), 130),
        LockAction::Swallow
    );
    assert_eq!(
        lock3.see(LockEvent::MouseUp { slot: 1 }, 140),
        LockAction::PassMouseUpAtSaved
    );
}

#[test]
fn left_shift_pre_tap_and_right_shift_post_tap_pass_final_release_in_both_orders() {
    // Order A (with union_post_enable): Left Shift (56) down pre-tap,
    // Right Shift (60) down post-tap before snapshot, then release 56 -> 60.
    let mut lock_a = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock_a.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), Some(true)), 110),
        LockAction::Swallow
    );
    lock_a.union_post_enable(0, Modifiers::SHIFT, &[L_SHIFT, R_SHIFT]);
    // Releasing Left Shift while Right Shift is still down keeps SHIFT active.
    assert_eq!(
        lock_a.see(mod_ev(Modifiers::SHIFT, Some(L_SHIFT), Some(false)), 120),
        LockAction::Swallow
    );
    // Releasing Right Shift clears SHIFT (1 -> 0): MUST pass through!
    assert_eq!(
        lock_a.see(mod_ev(Modifiers::empty(), Some(R_SHIFT), Some(false)), 130),
        LockAction::PassModifiers(Modifiers::empty())
    );

    // Order B (with union_post_enable): Left Shift (56) down pre-tap,
    // Right Shift (60) down post-tap before snapshot, then release 60 -> 56.
    let mut lock_b = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock_b.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), Some(true)), 110),
        LockAction::Swallow
    );
    lock_b.union_post_enable(0, Modifiers::SHIFT, &[L_SHIFT, R_SHIFT]);
    assert_eq!(
        lock_b.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), Some(false)), 120),
        LockAction::Swallow
    );
    assert_eq!(
        lock_b.see(mod_ev(Modifiers::empty(), Some(L_SHIFT), Some(false)), 130),
        LockAction::PassModifiers(Modifiers::empty())
    );

    // Both release orders also pass even when releases happen BEFORE union_post_enable.
    let mut lock_c = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock_c.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), Some(true)), 110),
        LockAction::Swallow
    );
    assert_eq!(
        lock_c.see(mod_ev(Modifiers::SHIFT, Some(L_SHIFT), Some(false)), 120),
        LockAction::Swallow
    );
    assert_eq!(
        lock_c.see(mod_ev(Modifiers::empty(), Some(R_SHIFT), Some(false)), 130),
        LockAction::PassModifiers(Modifiers::empty())
    );

    let mut lock_d = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock_d.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), Some(true)), 110),
        LockAction::Swallow
    );
    assert_eq!(
        lock_d.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), Some(false)), 120),
        LockAction::Swallow
    );
    assert_eq!(
        lock_d.see(mod_ev(Modifiers::empty(), Some(L_SHIFT), Some(false)), 130),
        LockAction::PassModifiers(Modifiers::empty())
    );
}

#[test]
fn pure_in_lock_left_and_right_shift_stays_swallowed_in_both_orders() {
    for (first_up, second_up) in [(L_SHIFT, R_SHIFT), (R_SHIFT, L_SHIFT)] {
        let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock.see(mod_ev(Modifiers::SHIFT, Some(L_SHIFT), Some(true)), 110),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), Some(true)), 115),
            LockAction::Swallow
        );
        // Both keycodes were swallowed, so post-enable union must NOT promote SHIFT.
        lock.union_post_enable(0, Modifiers::SHIFT, &[L_SHIFT, R_SHIFT]);
        assert_eq!(
            lock.see(mod_ev(Modifiers::SHIFT, Some(first_up), Some(false)), 120),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(
                mod_ev(Modifiers::empty(), Some(second_up), Some(false)),
                130
            ),
            LockAction::Swallow
        );
    }
}

#[test]
fn caps_lock_and_fn_track_pre_tap_versus_in_lock_separately() {
    // Fn (63) pressed pre-tap and released during lock passes through.
    let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    lock.union_post_enable(0, Modifiers::SECONDARY_FN, &[FN_KEY]);
    assert_eq!(
        lock.see(mod_ev(Modifiers::empty(), Some(FN_KEY), Some(false)), 120),
        LockAction::PassModifiers(Modifiers::empty())
    );

    // Caps Lock (57) tapped ON in-lock stays swallowed across latch + toggle-off.
    let mut lock2 = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock2.see(
            mod_ev(Modifiers::ALPHA_SHIFT, Some(CAPS_LOCK), Some(true)),
            110
        ),
        LockAction::Swallow
    );
    lock2.union_post_enable(0, Modifiers::ALPHA_SHIFT, &[]);
    assert_eq!(
        lock2.see(
            mod_ev(Modifiers::empty(), Some(CAPS_LOCK), Some(false)),
            130
        ),
        LockAction::Swallow
    );
}

#[test]
fn in_lock_press_and_repeat_still_swallow_matching_release_even_at_expiry() {
    let mut lock = InputLock::new(100, 500, 0, Modifiers::empty());
    assert_eq!(
        lock.see(
            LockEvent::KeyDown {
                keycode: 13,
                mods: Modifiers::empty(),
                is_repeat: false,
            },
            200
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock.see(
            LockEvent::KeyDown {
                keycode: 13,
                mods: Modifiers::empty(),
                is_repeat: true,
            },
            250
        ),
        LockAction::Swallow
    );
    assert_eq!(lock.swallowed_key_downs(), 1);
    assert_eq!(
        lock.see(LockEvent::KeyUp { keycode: 13 }, 600),
        LockAction::UnlockExpired(ExpiryEvent::Swallow)
    );
}

#[test]
fn ambiguous_pressed_none_left_shift_release_before_snapshot_passes_final_clear() {
    // Astra Round 4 scenario:
    // Left Shift (56) down pre-tap -> Right Shift (60) down post-tap ->
    // Left Shift (56) releases BEFORE union_post_enable with `pressed: None`
    // (missing device-side flags) -> union_post_enable sees only Right Shift
    // (60) still down -> final Right Shift (60) release MUST pass through!
    for r_down_pressed in [None, Some(true)] {
        let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), r_down_pressed), 110),
            LockAction::Swallow
        );
        // Left Shift releases while Right Shift keeps SHIFT high, with no side flags.
        assert_eq!(
            lock.see(mod_ev(Modifiers::SHIFT, Some(L_SHIFT), None), 120),
            LockAction::Swallow
        );
        // Post-enable snapshot now sees ONLY Right Shift (60) still down.
        lock.union_post_enable(0, Modifiers::SHIFT, &[R_SHIFT]);
        // Final Right Shift release (SHIFT 1 -> 0) must pass through so Shift never sticks.
        assert_eq!(
            lock.see(mod_ev(Modifiers::empty(), Some(R_SHIFT), Some(false)), 130),
            LockAction::PassModifiers(Modifiers::empty())
        );
    }

    // Same sequence without union_post_enable, plus expiry boundary check.
    let mut lock_exp = InputLock::new(100, 500, 0, Modifiers::empty());
    assert_eq!(
        lock_exp.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), None), 110),
        LockAction::Swallow
    );
    assert_eq!(
        lock_exp.see(mod_ev(Modifiers::SHIFT, Some(L_SHIFT), None), 120),
        LockAction::Swallow
    );
    assert_eq!(
        lock_exp.see(mod_ev(Modifiers::empty(), Some(R_SHIFT), None), 600),
        LockAction::UnlockExpired(ExpiryEvent::PassModifiers(Modifiers::empty()))
    );

    // Reverse release order with `pressed: None` (Right Shift up, then Left Shift up).
    let mut lock_rev = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
    assert_eq!(
        lock_rev.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), None), 110),
        LockAction::Swallow
    );
    assert_eq!(
        lock_rev.see(mod_ev(Modifiers::SHIFT, Some(R_SHIFT), None), 120),
        LockAction::Swallow
    );
    assert_eq!(
        lock_rev.see(mod_ev(Modifiers::empty(), Some(L_SHIFT), None), 130),
        LockAction::PassModifiers(Modifiers::empty())
    );

    // Ambiguous Shift must NOT leak `SHIFT = 1` when an unrelated pre-lock
    // modifier (COMMAND) releases before Shift clears, yet Shift's final
    // 1 -> 0 release still passes through cleanly.
    let mut lock_cmd = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::COMMAND);
    assert_eq!(
        lock_cmd.see(
            mod_ev(Modifiers::COMMAND | Modifiers::SHIFT, Some(R_SHIFT), None),
            110
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock_cmd.see(
            mod_ev(Modifiers::COMMAND | Modifiers::SHIFT, Some(L_SHIFT), None),
            120
        ),
        LockAction::Swallow
    );
    assert_eq!(
        lock_cmd.see(mod_ev(Modifiers::SHIFT, Some(L_CMD), Some(false)), 130),
        LockAction::PassModifiers(Modifiers::empty())
    );
    assert_eq!(
        lock_cmd.see(mod_ev(Modifiers::empty(), Some(R_SHIFT), Some(false)), 140),
        LockAction::PassModifiers(Modifiers::empty())
    );
}

#[test]
fn ambiguous_in_lock_shifts_never_promote_to_prelock_or_leak_on_command_release() {
    // Astra Round 5 scenario: Command held before lock -> press Left & Right
    // Shift during lock (`pressed: None`) -> release either Shift (`pressed: None`,
    // aggregate SHIFT still 1) -> release Command: Command release MUST NOT
    // leak SHIFT=1, and the final Shift 1 -> 0 release still clears cleanly.
    for (first_down, second_down, first_up, second_up) in [
        (L_SHIFT, R_SHIFT, L_SHIFT, R_SHIFT),
        (L_SHIFT, R_SHIFT, R_SHIFT, L_SHIFT),
        (R_SHIFT, L_SHIFT, R_SHIFT, L_SHIFT),
        (R_SHIFT, L_SHIFT, L_SHIFT, R_SHIFT),
    ] {
        let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::COMMAND);
        assert_eq!(
            lock.see(
                mod_ev(
                    Modifiers::COMMAND | Modifiers::SHIFT,
                    Some(first_down),
                    None
                ),
                110
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(
                mod_ev(
                    Modifiers::COMMAND | Modifiers::SHIFT,
                    Some(second_down),
                    None
                ),
                120
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(
                mod_ev(Modifiers::COMMAND | Modifiers::SHIFT, Some(first_up), None),
                130
            ),
            LockAction::Swallow
        );
        // Even if union_post_enable or an unrelated in-lock modifier (Option)
        // runs while SHIFT is ambiguous, SHIFT must never be promoted to prelock.
        lock.union_post_enable(
            0,
            Modifiers::COMMAND | Modifiers::SHIFT,
            &[L_CMD, second_up],
        );
        assert_eq!(
            lock.see(
                mod_ev(
                    Modifiers::COMMAND | Modifiers::SHIFT | Modifiers::OPTION,
                    Some(L_OPT),
                    Some(true),
                ),
                135
            ),
            LockAction::Swallow
        );
        // Releasing pre-lock Command must NOT leak SHIFT=1 (or OPTION=1).
        assert_eq!(
            lock.see(
                mod_ev(
                    Modifiers::SHIFT | Modifiers::OPTION,
                    Some(L_CMD),
                    Some(false)
                ),
                140
            ),
            LockAction::PassModifiers(Modifiers::empty())
        );
        // Final Shift 1 -> 0 release still clears cleanly with OPTION stripped.
        assert_eq!(
            lock.see(mod_ev(Modifiers::OPTION, Some(second_up), Some(false)), 150),
            LockAction::PassModifiers(Modifiers::empty())
        );
        // Releasing in-lock Option stays swallowed.
        assert_eq!(
            lock.see(mod_ev(Modifiers::empty(), Some(L_OPT), Some(false)), 160),
            LockAction::Swallow
        );
    }
}

#[test]
fn only_yolo_locks_at_grant_open_preserving_auto_lead() {
    assert!(lock_at_grant_open(Mode::Yolo));
    assert!(!lock_at_grant_open(Mode::Auto));
    assert!(!lock_at_grant_open(Mode::Ask));
}
