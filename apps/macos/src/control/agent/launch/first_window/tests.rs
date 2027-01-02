use super::*;
use std::cell::Cell;

fn display_bounds() -> Rect {
    Rect::new(1728.0, 0.0, 1280.0, 800.0)
}

fn on_display() -> Rect {
    Rect::new(1900.0, 100.0, 800.0, 600.0)
}

fn on_user_screen() -> Rect {
    Rect::new(100.0, 100.0, 800.0, 600.0)
}

#[test]
fn reservation_decision_fails_only_on_explicit_omniwm_refusal() {
    let refused = reservation_decision(
        LaunchReservation::Refused("ownerInstanceUnavailable".into()),
        "Notes",
        true,
    );
    assert!(
        matches!(refused, ReservationOutcome::Fail(ref msg) if msg.contains("ownerInstanceUnavailable") && msg.contains("remains hidden")),
        "explicit OmniWM refusal must hard-fail the launch"
    );

    assert!(matches!(
        reservation_decision(
            LaunchReservation::Unavailable("OmniWM stopped running".into()),
            "Notes",
            true,
        ),
        ReservationOutcome::Continue(None)
    ));
    assert!(matches!(
        reservation_decision(LaunchReservation::NotNeeded, "Notes", true),
        ReservationOutcome::Continue(None)
    ));

    let unseen = Placement::Incomplete { saw_window: false };
    let answer = |windows, incomplete| {
        Some(ax::QuickWindows {
            windows,
            incomplete,
        })
    };
    let none = answer(vec![], false);
    // The app says it has no window, and none OmniWM could take: a slow
    // app, or one whose deferred window waits for it to show.
    assert!(should_unhide_after_incomplete(
        &unseen,
        false,
        none.as_ref()
    ));
    // OmniWM may take a new window the launch didn't reserve.
    assert!(!should_unhide_after_incomplete(
        &unseen,
        true,
        none.as_ref()
    ));
    let window = ax::QuickWindow {
        id: 1,
        frame: None,
        described: false,
        role: ax::QuickRole::Undescribed,
    };
    for windows in [None, answer(vec![], true), answer(vec![window], false)] {
        assert!(!should_unhide_after_incomplete(
            &unseen,
            false,
            windows.as_ref()
        ));
    }
    for placement in [
        Placement::Incomplete { saw_window: true },
        Placement::Cancelled,
    ] {
        assert!(!should_unhide_after_incomplete(
            &placement,
            false,
            none.as_ref()
        ));
    }
}

#[test]
fn a_deferred_window_moved_onto_the_display_shows_its_app_once_reserved() {
    let bounds = display_bounds();
    let main = cg::display_bounds(cg::main_display());
    let corner = Rect::new(main.x, main.y + main.height - 500.0, 500.0, 500.0);
    let step_with = |outcome: &ax::MoveAllOutcome, may_make, frame| {
        let frames = || vec![(1, 0, frame)];
        evaluate_move_outcome(outcome, may_make, bounds, None, frames, || None)
    };
    let step = |outcome: &ax::MoveAllOutcome, may_make| {
        step_with(
            outcome,
            may_make,
            if outcome.moved.is_empty() {
                corner
            } else {
                on_display()
            },
        )
    };
    let deferred = ax::MoveAllOutcome {
        unmade: 1,
        ..ax::MoveAllOutcome::default()
    };
    let retry = AttemptOutcome::Retry { saw_window: true };
    assert_eq!(step(&deferred, true), AttemptOutcome::Placed(vec![]));
    assert_eq!(step(&deferred, false), retry);
    // A window Accessibility left out would show with it.
    let left_out = Rect::new(100.0, 100.0, 500.0, 500.0);
    assert_eq!(step_with(&deferred, true, left_out), retry);
    let beside = ax::MoveAllOutcome {
        moved: vec![1],
        unmade: 1,
        ..ax::MoveAllOutcome::default()
    };
    assert_eq!(step(&beside, true), AttemptOutcome::Placed(vec![1]));
    let with_third = || vec![(1, 0, on_display()), (2, 0, left_out)];
    assert_eq!(
        evaluate_move_outcome(&beside, true, bounds, None, with_third, || None),
        retry
    );
    let failed = ax::MoveAllOutcome {
        failed: 1,
        ..deferred
    };
    assert_eq!(step(&failed, true), retry);
}

#[test]
fn mixed_success_and_undescribed_ax_windows_never_unhide_app() {
    let bounds = display_bounds();
    let frames = vec![(1, 0, on_display()), (2, 0, on_user_screen())];

    let mixed = ax::MoveAllOutcome {
        moved: vec![1],
        failed: 1,
        ..ax::MoveAllOutcome::default()
    };
    assert_eq!(
        evaluate_move_outcome(&mixed, false, bounds, None, || frames.clone(), || None),
        AttemptOutcome::Retry { saw_window: true }
    );

    let with_undescribed = ax::MoveAllOutcome {
        moved: vec![1],
        undescribed: 1,
        ..ax::MoveAllOutcome::default()
    };
    assert_eq!(
        evaluate_move_outcome(
            &with_undescribed,
            false,
            bounds,
            None,
            || vec![(1, 0, on_display())],
            || None,
        ),
        AttemptOutcome::Retry { saw_window: true }
    );

    // Both reported moved, but window 2 has not landed inside display bounds yet.
    let unconfirmed = ax::MoveAllOutcome {
        moved: vec![1, 2],
        failed: 0,
        unmade: 0,
        undescribed: 0,
        unapproved: 0,
        cancelled: false,
    };
    assert_eq!(
        evaluate_move_outcome(
            &unconfirmed,
            false,
            bounds,
            None,
            || frames.clone(),
            || None
        ),
        AttemptOutcome::Retry { saw_window: true }
    );

    // Window 2 missing from WindowServer frames also stays unconfirmed.
    assert_eq!(
        evaluate_move_outcome(
            &unconfirmed,
            false,
            bounds,
            None,
            || vec![(1, 0, on_display())],
            || None,
        ),
        AttemptOutcome::Retry { saw_window: true }
    );

    // Only once every eligible window moved, none is undescribed, AND all sit in bounds.
    assert_eq!(
        evaluate_move_outcome(
            &unconfirmed,
            false,
            bounds,
            None,
            || vec![(1, 0, on_display()), (2, 0, on_display())],
            || None,
        ),
        AttemptOutcome::Placed(vec![1, 2])
    );

    for outcome in [&mixed, &with_undescribed] {
        let unhid = Cell::new(false);
        let start = Instant::now();
        let placement = futures::executor::block_on(run_show_on_display(PlacementRun {
            attempts: 3,
            deadline: start + Duration::from_secs(5),
            still_valid: &|| true,
            attempt_place: |_| {
                let step =
                    evaluate_move_outcome(outcome, true, bounds, None, || frames.clone(), || None);
                async move { step }
            },
            stop_hide: || async {},
            unhide: |_| {
                unhid.set(true);
                async { true }
            },
            now: || start,
            sleep: |_| async {},
        }));
        assert_eq!(placement, Placement::Incomplete { saw_window: true });
        assert!(!unhid.get(), "incomplete AX placement must never unhide");
        assert!(!should_unhide_after_incomplete(&placement, false, None));
    }
}

#[test]
fn overall_deadline_bounds_retries_across_attempts() {
    let start = Instant::now();
    let clock = Cell::new(start);
    let attempts_run = Cell::new(0u32);
    let unhid = Cell::new(false);
    let placement = futures::executor::block_on(run_show_on_display(PlacementRun {
        attempts: PLACEMENT_ATTEMPTS,
        deadline: start + Duration::from_secs(5),
        still_valid: &|| true,
        attempt_place: |_| {
            attempts_run.set(attempts_run.get() + 1);
            clock.set(clock.get() + Duration::from_secs(2));
            async { AttemptOutcome::Retry { saw_window: false } }
        },
        stop_hide: || async {},
        unhide: |_| {
            unhid.set(true);
            async { true }
        },
        now: || clock.get(),
        sleep: |d| {
            clock.set(clock.get() + d);
            async {}
        },
    }));
    assert_eq!(placement, Placement::Incomplete { saw_window: false });
    assert_eq!(attempts_run.get(), 3);
    assert!(!unhid.get());
}

#[test]
fn validity_guard_trips_on_user_action_takeover_or_display_end() {
    let live = Arc::new(AtomicBool::new(true));
    let stopped = Arc::new(AtomicBool::new(false));
    let acted = Arc::new(AtomicBool::new(false));
    let guard = build_validity_guard(
        Arc::clone(&live),
        {
            let stopped = Arc::clone(&stopped);
            move || stopped.load(Ordering::Acquire)
        },
        {
            let acted = Arc::clone(&acted);
            move || acted.load(Ordering::Acquire)
        },
    );
    assert!(guard());

    // User action during async waits trips the guard and cancels before move/unhide.
    acted.store(true, Ordering::Release);
    assert!(!guard());
    let start = Instant::now();
    let moved = Cell::new(false);
    let unhid = Cell::new(false);
    let placement = futures::executor::block_on(run_show_on_display(PlacementRun {
        attempts: 5,
        deadline: start + Duration::from_secs(5),
        still_valid: &*guard,
        attempt_place: |_| {
            moved.set(true);
            async { AttemptOutcome::Placed(vec![1]) }
        },
        stop_hide: || async {},
        unhide: |_| {
            unhid.set(true);
            async { true }
        },
        now: || start,
        sleep: |_| async {},
    }));
    assert_eq!(placement, Placement::Cancelled);
    assert!(!moved.get());
    assert!(!unhid.get());

    // Reset user action; Takeover during stop_hide suppresses unhide.
    acted.store(false, Ordering::Release);
    assert!(guard());
    let unhid = Cell::new(false);
    let placement = futures::executor::block_on(run_show_on_display(PlacementRun {
        attempts: 5,
        deadline: start + Duration::from_secs(5),
        still_valid: &*guard,
        attempt_place: |_| async { AttemptOutcome::Placed(vec![1]) },
        stop_hide: || {
            stopped.store(true, Ordering::Release);
            async {}
        },
        unhide: |_| {
            unhid.set(true);
            async { true }
        },
        now: || start,
        sleep: |_| async {},
    }));
    assert_eq!(placement, Placement::Cancelled);
    assert!(!unhid.get());
}
