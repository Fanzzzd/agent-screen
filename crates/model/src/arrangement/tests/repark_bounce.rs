use super::*;

#[test]
fn pre_move_viewport_shift_handles_windows_left_at_old_and_following_mid() {
    let user = Rect::new(0., 0., 1512., 982.);
    let old_314 = Rect::new(1512., -3140., 2560., 1440.);
    let new_314 = Rect::new(5512., -2240., 2560., 1440.);
    let bounced = Rect::new(3., 37., 600., 300.);

    // 1. Overlapping `old` vs `mid`, window stayed at `old` (WindowServer #204).
    // Must use `old` as reference (landing 40 pt below top of `new`), never `mid`
    // (which would throw it 520 pt above `new`). Tested for both recorded & unrecorded.
    let mid_overlap = Rect::new(1512., -2580., 2560., 1440.);
    let pre_at_old = Rect::new(1552., -3100., 800., 700.);
    let w_rec = WindowTarget {
        pid: 50,
        window_id: 401,
    };
    let w_unrec = WindowTarget {
        pid: 51,
        window_id: 402,
    };
    let mut repark = ReparkState::default();
    repark.note_adopted(314, old_314);
    let (g1, _) = repark.begin(&[314]).unwrap();
    let (shifts, _) = repark.plan_shifts(
        g1,
        &[314],
        &[(314, new_314)],
        &[user],
        &[(1, user), (314, mid_overlap)],
        &[
            WindowSample {
                target: w_rec,
                bounds: pre_at_old,
                recorded_owner: Some(314),
                recover_if_bounced: true,
                pre_move_bounds: Some(pre_at_old),
            },
            WindowSample {
                target: w_unrec,
                bounds: bounced,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(pre_at_old),
            },
        ],
    );
    assert_eq!(
        shifts,
        vec![
            WindowShift {
                target: w_rec,
                next: Rect::new(5552., -2200., 800., 700.),
                old_rect: old_314,
                display_rect: new_314,
                allow_bounce: true,
            },
            WindowShift {
                target: w_unrec,
                next: Rect::new(5552., -2200., 800., 700.),
                old_rect: old_314,
                display_rect: new_314,
                allow_bounce: true,
            },
        ]
    );
    repark.finish(g1);

    // 2. Non-overlapping `old` vs `mid`: window stayed at `old` vs window followed `mid`.
    let mid_disjoint = Rect::new(4072., -1440., 2560., 1440.);
    let w_stayed = WindowTarget {
        pid: 52,
        window_id: 403,
    };
    let w_followed = WindowTarget {
        pid: 53,
        window_id: 404,
    };
    let pre_followed = Rect::new(4112., -1400., 800., 600.); // 40 pt from top-left of mid_disjoint
    let mut disjoint = ReparkState::default();
    disjoint.note_adopted(314, old_314);
    let (g2, _) = disjoint.begin(&[314]).unwrap();
    let (shifts2, _) = disjoint.plan_shifts(
        g2,
        &[314],
        &[(314, new_314)],
        &[user],
        &[(1, user), (314, mid_disjoint)],
        &[
            WindowSample {
                target: w_stayed,
                bounds: bounced,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(pre_at_old),
            },
            WindowSample {
                target: w_followed,
                bounds: bounced,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(pre_followed),
            },
        ],
    );
    assert_eq!(
        shifts2,
        vec![
            WindowShift {
                target: w_stayed,
                next: Rect::new(5552., -2200., 800., 700.),
                old_rect: old_314,
                display_rect: new_314,
                allow_bounce: true,
            },
            WindowShift {
                target: w_followed,
                next: Rect::new(5552., -2200., 800., 600.),
                old_rect: mid_disjoint,
                display_rect: new_314,
                allow_bounce: true,
            },
        ]
    );
}

#[test]
fn round_trip_repark_recovers_bounced_windows_without_moving_stationary_ones() {
    let user = Rect::new(0., 0., 1512., 982.);
    let left_ext = Rect::new(-2560., 0., 2560., 1440.);
    // macOS bumped 314 from `old` to `mid`, then `tuck_away` parked it right back at `old`.
    let old_314 = Rect::new(1512., -1440., 2560., 1440.);
    let mid_314 = Rect::new(4072., -1440., 2560., 1440.);
    let w_stayed = WindowTarget {
        pid: 70,
        window_id: 501,
    };
    let w_bounced_unrec = WindowTarget {
        pid: 71,
        window_id: 502,
    };
    let w_bounced_from_mid = WindowTarget {
        pid: 72,
        window_id: 503,
    };
    let w_user = WindowTarget {
        pid: 73,
        window_id: 504,
    };

    let stayed_frame = Rect::new(1600., -1300., 800., 600.);
    let bounced_pre = Rect::new(1552., -1400., 842., 691.);
    let mid_pre = Rect::new(4152., -1360., 700., 500.); // (80, 80) inside mid_314
    let bounced_live = Rect::new(3., 37., 600., 300.);
    let user_frame = Rect::new(100., 100., 900., 600.);

    let mut repark = ReparkState::default();
    repark.note_adopted(314, old_314);
    let (g1, _) = repark.begin(&[314]).unwrap();
    let (shifts, active_moves) = repark.plan_shifts(
        g1,
        &[314],
        &[(314, old_314)],
        &[user, left_ext],
        &[(1, user), (2, left_ext), (314, mid_314)],
        &[
            WindowSample {
                target: w_stayed,
                bounds: stayed_frame,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(stayed_frame),
            },
            WindowSample {
                target: w_bounced_unrec,
                bounds: bounced_live,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(bounced_pre),
            },
            WindowSample {
                target: w_bounced_from_mid,
                bounds: bounced_live,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(mid_pre),
            },
            WindowSample {
                target: w_user,
                bounds: user_frame,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(user_frame),
            },
        ],
    );
    assert!(active_moves.is_empty());
    assert_eq!(
        shifts,
        vec![
            WindowShift {
                target: w_bounced_unrec,
                next: bounced_pre,
                old_rect: old_314,
                display_rect: old_314,
                allow_bounce: true,
            },
            WindowShift {
                target: w_bounced_from_mid,
                next: Rect::new(1592., -1360., 700., 500.),
                old_rect: mid_314,
                display_rect: old_314,
                allow_bounce: true,
            },
        ]
    );
}

#[test]
fn chain_move_does_not_misattribute_unrecorded_window_to_second_display() {
    let user = Rect::new(0., 0., 1512., 982.);
    let r1 = Rect::new(2560., -800., 1280., 800.);
    let r2 = Rect::new(3840., -800., 1280., 800.);
    let r3 = Rect::new(5120., -800., 1280., 800.);
    let chain_win = WindowTarget {
        pid: 60,
        window_id: 405,
    };
    let mut chain = ReparkState::default();
    chain.note_adopted(10, r1);
    chain.note_adopted(20, r2);
    let (g, _) = chain.begin(&[10, 20]).unwrap();
    let (chain_shifts, _) = chain.plan_shifts(
        g,
        &[10, 20],
        &[(10, r2), (20, r3)],
        &[user],
        &[(1, user), (10, r1), (20, r2)],
        &[WindowSample {
            target: chain_win,
            bounds: Rect::new(3940., -700., 500., 400.),
            recorded_owner: None,
            recover_if_bounced: false,
            pre_move_bounds: Some(Rect::new(2660., -700., 500., 400.)),
        }],
    );
    assert!(chain_shifts.is_empty());
}

#[test]
fn user_display_overlapping_old_parked_rect_preserves_left_and_reopened_guards() {
    // External User Display now covers the old parked slot (1512, -1440).
    let old_314 = Rect::new(1512., -1440., 2560., 1440.);
    let new_314 = Rect::new(4072., -1440., 2560., 1440.);
    let ext_user = Rect::new(1512., -229., 2560., 1440.);
    let on_overlap_user = Rect::new(1600., -100., 800., 600.); // intersects old_314 AND centered on ext_user
    let next = Rect::new(4160., -100., 800., 600.);

    // Execution guards: even though `live` intersects `old_rect`, `live_on_users`
    // is true so `still_on_old` is false -> both `reopened_user_took` and
    // `marked_left` abort the shift.
    let base = ShiftExecutionCheck {
        live: on_overlap_user,
        from: Some(on_overlap_user),
        old_rect: old_314,
        next,
        display_rect: new_314,
        pass: ShiftPassKind::ActiveMove,
        owner: ShiftOwnerKind::Recorded { marked_left: false },
        live_on_users: true,
        reopened_user_took: true,
    };
    assert!(!should_execute_shift(base));
    assert!(!should_execute_shift(ShiftExecutionCheck {
        owner: ShiftOwnerKind::Recorded { marked_left: true },
        reopened_user_took: false,
        ..base
    }));

    // Planning guard: ended Review Display or `left` record (`recover_if_bounced = false`)
    // sitting on the overlapping User Display is not planned for a shift either.
    let w_left = WindowTarget {
        pid: 80,
        window_id: 601,
    };
    let mut repark = ReparkState::default();
    repark.note_adopted(314, old_314);
    let (g, _) = repark.begin(&[314]).unwrap();
    let (shifts, _) = repark.plan_shifts(
        g,
        &[314],
        &[(314, new_314)],
        &[ext_user],
        &[(2, ext_user), (314, old_314)],
        &[WindowSample {
            target: w_left,
            bounds: on_overlap_user,
            recorded_owner: Some(314),
            recover_if_bounced: false,
            pre_move_bounds: Some(on_overlap_user),
        }],
    );
    assert!(shifts.is_empty());
}

#[test]
fn shift_execution_guards_enforce_user_interaction_reopen_left_and_retry_boundaries() {
    let old = Rect::new(1512., -3140., 2560., 1440.);
    let new = Rect::new(5512., -2240., 2560., 1440.);
    let bounced = Rect::new(3., 37., 663., 251.);
    let next = Rect::new(5520., -2198., 842., 691.);
    let base = ShiftExecutionCheck {
        live: bounced,
        from: Some(Rect::new(1520., -3098., 842., 691.)),
        old_rect: old,
        next,
        display_rect: new,
        pass: ShiftPassKind::ActiveMove,
        owner: ShiftOwnerKind::Unrecorded {
            user_acted_since_capture: false,
        },
        live_on_users: true,
        reopened_user_took: false,
    };
    // Clean mid-flight bounce onto a User Display executes.
    assert!(should_execute_shift(base));
    // User interacted with the unrecorded app since capture -> abort (active & retry).
    assert!(!should_execute_shift(ShiftExecutionCheck {
        owner: ShiftOwnerKind::Unrecorded {
            user_acted_since_capture: true,
        },
        ..base
    }));
    assert!(!should_execute_shift(ShiftExecutionCheck {
        pass: ShiftPassKind::Retry {
            from_on_users: true,
        },
        from: Some(bounced),
        owner: ShiftOwnerKind::Unrecorded {
            user_acted_since_capture: true,
        },
        ..base
    }));
    // Unrecorded window moved somewhere off user displays (e.g. another Agent Display) -> abort.
    assert!(!should_execute_shift(ShiftExecutionCheck {
        live: Rect::new(8000., -800., 800., 600.),
        live_on_users: false,
        ..base
    }));
    // Reopened window on a User Display after user took its app -> abort; still on `old` -> shift.
    assert!(!should_execute_shift(ShiftExecutionCheck {
        owner: ShiftOwnerKind::Recorded { marked_left: false },
        reopened_user_took: true,
        ..base
    }));
    assert!(should_execute_shift(ShiftExecutionCheck {
        owner: ShiftOwnerKind::Recorded { marked_left: false },
        live: Rect::new(1520., -3098., 842., 691.),
        live_on_users: false,
        reopened_user_took: true,
        ..base
    }));
    // Recorded window marked `left` off `old` -> abort; still on `old` -> shift.
    assert!(!should_execute_shift(ShiftExecutionCheck {
        owner: ShiftOwnerKind::Recorded { marked_left: true },
        ..base
    }));
    assert!(should_execute_shift(ShiftExecutionCheck {
        owner: ShiftOwnerKind::Recorded { marked_left: true },
        live: Rect::new(1520., -3098., 842., 691.),
        live_on_users: false,
        ..base
    }));
    // Already landed on `new` -> skip.
    assert!(!should_execute_shift(ShiftExecutionCheck {
        live: next,
        live_on_users: false,
        ..base
    }));
    // Delayed retry on untouched bounced frame executes; moved on retry aborts (#413).
    assert!(should_execute_shift(ShiftExecutionCheck {
        pass: ShiftPassKind::Retry {
            from_on_users: true,
        },
        from: Some(bounced),
        ..base
    }));
    assert!(!should_execute_shift(ShiftExecutionCheck {
        pass: ShiftPassKind::Retry {
            from_on_users: true,
        },
        from: Some(bounced),
        live: Rect::new(400., 300., 663., 251.),
        ..base
    }));
}
