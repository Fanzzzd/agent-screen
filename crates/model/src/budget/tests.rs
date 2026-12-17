use super::*;

const WINDOW: Duration = Duration::from_secs(600);

#[test]
fn made_limit_allows_up_to_the_limit() {
    let start = crate::test_instant();
    let mut limit = MadeLimit::new(3, WINDOW);
    for i in 0..3 {
        let at = start + Duration::from_secs(i);
        assert_eq!(limit.allows(at, None), Ok(()));
        limit.record(at);
    }
    let at = start + Duration::from_secs(100);
    assert_eq!(limit.allows(at, None), Err(Duration::from_secs(500)));
}

#[test]
fn made_limit_frees_a_slot_once_the_oldest_leaves_the_window() {
    let start = crate::test_instant();
    let mut limit = MadeLimit::new(2, WINDOW);
    limit.record(start);
    limit.record(start + Duration::from_secs(300));
    assert!(
        limit
            .allows(start + Duration::from_secs(600), None)
            .is_err()
    );
    assert_eq!(limit.allows(start + Duration::from_secs(601), None), Ok(()));
    limit.record(start + Duration::from_secs(601));
    assert_eq!(
        limit.allows(start + Duration::from_secs(700), None),
        Err(Duration::from_secs(200))
    );
}

#[test]
fn made_limit_takes_an_override() {
    let start = crate::test_instant();
    let mut limit = MadeLimit::new(1, WINDOW);
    limit.record(start);
    assert!(limit.allows(start, None).is_err());
    assert_eq!(limit.allows(start, Some(12)), Ok(()));
}

#[test]
fn color_budget_allows_before_the_first_count() {
    let state = ColorState {
        records: None,
        helper_ready: false,
    };
    assert_eq!(state.allows(100, 0, 0), Budget::Allow);
}

#[test]
fn color_budget_allows_while_in_time() {
    // 4 displays, 10 records, no helper: 4 * (1 + 2) = 12 ms.
    let state = ColorState {
        records: Some(10),
        helper_ready: false,
    };
    assert_eq!(state.request_ms(4), 12.0);
    assert_eq!(state.allows(3, 0, 0), Budget::Allow);
}

#[test]
fn color_budget_releases_spares_when_that_is_enough() {
    // 100 records, no helper: 21 ms a display, so 1 fits and 2 don't.
    let state = ColorState {
        records: Some(100),
        helper_ready: false,
    };
    assert_eq!(state.allows(1, 0, 0), Budget::Refuse);
    assert_eq!(state.allows(1, 0, 1), Budget::Release { spares: true });
}

/// Displays agents already ended used to cost the budget with nothing
/// to release them, and `create_display` was refused (#286).
#[test]
fn color_budget_releases_retiring_displays_first() {
    // 100 records, no helper: 21 ms a display, so 1 fits and 2 don't.
    let state = ColorState {
        records: Some(100),
        helper_ready: false,
    };
    assert_eq!(state.allows(1, 1, 0), Budget::Release { spares: false });
    assert_eq!(state.allows(1, 1, 1), Budget::Release { spares: false });
    assert_eq!(state.allows(2, 1, 1), Budget::Release { spares: true });
    assert_eq!(state.allows(3, 1, 1), Budget::Refuse);
}

#[test]
fn color_budget_refuses_when_spares_are_not_enough() {
    let state = ColorState {
        records: Some(100),
        helper_ready: false,
    };
    assert_eq!(state.allows(3, 0, 1), Budget::Refuse);
}

#[test]
fn helper_makes_records_cheaper() {
    // 100 records: 21 ms a display without the helper, 6 ms with it.
    let without = ColorState {
        records: Some(100),
        helper_ready: false,
    };
    let with = ColorState {
        helper_ready: true,
        ..without
    };
    assert_eq!(without.allows(2, 0, 0), Budget::Refuse);
    assert_eq!(with.allows(2, 0, 0), Budget::Allow);
}

#[test]
fn color_budget_never_releases_a_frozen_display() {
    use crate::arrangement::{Role, Screen, Side};
    use crate::model::Rect;
    // After a switch to the left, 20 holds a session on the right; the
    // ended 21 and the spare 22 beside it are frozen with it. 30 is a
    // spare on the new side.
    let ours = |id, x, y, order| Screen {
        id,
        rect: Rect::new(x, y, 1280., 800.),
        role: Role::Ours { order },
    };
    let screens = [
        Screen {
            id: 1,
            rect: Rect::new(0., 0., 2560., 1440.),
            role: Role::User,
        },
        ours(20, 2560., -800., 1),
        ours(21, 3840., -800., 2),
        ours(22, 2560., -1600., 3),
        ours(30, -1280., -800., 4),
    ];
    let old = OldSide::new(&screens, Side::Left, &[20], &[]);
    // 100 records, no helper: 21 ms a display, so 1 fits and 2 don't.
    let state = ColorState {
        records: Some(100),
        helper_ready: false,
    };
    // Five online: freeing the frozen two would not be enough anyway.
    assert_eq!(
        state.release_for_one_more(5, &[21], &[22, 30], &old),
        Err(Refused::default())
    );
    // One online: 30 alone makes room; 21 and 22 stay.
    assert_eq!(
        state.release_for_one_more(1, &[21], &[22, 30], &old),
        Ok(vec![30])
    );
    // Only frozen ones to release: refused, never released, and the
    // refusal says they would have made room.
    assert_eq!(
        state.release_for_one_more(1, &[21], &[22], &old),
        Err(Refused { held: vec![21, 22] })
    );
    // Once nothing on the old side is busy, they go as before.
    let thawed = OldSide::new(&screens, Side::Left, &[], &[]);
    assert_eq!(
        state.release_for_one_more(1, &[21], &[22], &thawed),
        Ok(vec![21])
    );
    assert_eq!(
        state.release_for_one_more(1, &[], &[], &old),
        Err(Refused::default())
    );
}

#[test]
fn a_refusal_at_the_budget_boundary_names_what_holds_the_room() {
    use crate::arrangement::{Role, Screen, Side};
    use crate::model::Rect;
    let ours = |id, x, y, order| Screen {
        id,
        rect: Rect::new(x, y, 1280., 800.),
        role: Role::Ours { order },
    };
    // The user switched to the left. On the right, 20 is a Review
    // Display the user has not finished, and the spare 22 beside it is
    // frozen with it. 30 has a session on the left.
    let screens = [
        Screen {
            id: 1,
            rect: Rect::new(0., 0., 2560., 1440.),
            role: Role::User,
        },
        ours(20, 2560., -800., 1),
        ours(22, 3840., -800., 2),
        ours(30, -1280., -800., 3),
    ];
    let old = OldSide::new(&screens, Side::Left, &[20, 30], &[]);
    // 45 records, no helper: 10 ms a display against 40 ms. The four
    // online fit exactly; a fifth doesn't, unless one goes first.
    let state = ColorState {
        records: Some(45),
        helper_ready: false,
    };
    assert_eq!(state.request_ms(4), BUDGET_MS);
    assert!(state.request_ms(5) > BUDGET_MS);
    // Releasing the spare 22 would make the room, as it did before the
    // freeze. It stays, and the refusal carries it.
    assert_eq!(
        state.allows(4, 0, 1),
        Budget::Release { spares: true },
        "without the freeze the spare goes and the display is made"
    );
    let refused = state
        .release_for_one_more(4, &[], &[22], &old)
        .expect_err("the frozen spare is not released");
    assert_eq!(refused, Refused { held: vec![22] });
    // The agent hears which display to have finished, by its handle.
    assert_eq!(old.busy_ids(), vec![20]);
    let text = refusal(
        4,
        &refused,
        &[Keeper {
            id: 20,
            label: "Claude · build".into(),
            keeps: Keeps::Review,
        }],
        &Room::default(),
    );
    assert!(
        text.contains(
            "ask the user to finish reviewing display 20 (\"Claude · build\") in Agent Screen"
        ),
        "{text}"
    );
    assert!(text.contains("1 unused Agent Display would make room"));
    assert!(text.contains("end one you no longer need with end_display"));
    assert!(
        text.replace("Claude · build", "").is_ascii(),
        "English only: {text}"
    );
    // The user finishes the review: 20 is gone, 22 thaws and makes room.
    let left = [screens[0], screens[2], screens[3]];
    let after = OldSide::new(&left, Side::Left, &[30], &[]);
    assert!(!after.frozen(22));
    assert_eq!(
        state.release_for_one_more(3, &[], &[22], &after),
        Ok(Vec::new())
    );
    assert_eq!(
        state.release_for_one_more(4, &[], &[22], &after),
        Ok(vec![22])
    );
}

#[test]
fn a_refusal_names_each_keeper_and_what_ends_it() {
    let held = Refused { held: vec![21, 22] };
    let text = refusal(
        6,
        &held,
        &[
            Keeper {
                id: 20,
                label: "Codex · docs".into(),
                keeps: Keeps::Session,
            },
            Keeper {
                id: 23,
                label: "Claude · build".into(),
                keeps: Keeps::Review,
            },
        ],
        &Room::default(),
    );
    assert!(text.starts_with("This Mac has 6 displays online"));
    assert!(text.contains("2 unused Agent Displays would make room, but they wait"));
    assert!(text.contains(
        "To make that room, end display 20 (\"Codex · docs\") with end_display if it is yours, and ask the user to finish reviewing display 23 (\"Claude · build\") in Agent Screen."
    ));
    // Only stray windows, or nothing counted yet, keep the side: no
    // display to name, and Agent Screen releases it by itself.
    let text = refusal(6, &held, &[], &Room::default());
    assert!(text.contains("call create_display again in a minute"));
    // Nothing frozen would have helped: the refusal is as it was.
    assert_eq!(
        refusal(6, &Refused::default(), &[], &Room::default()),
        "This Mac has 6 displays online, and with another, macOS would take longer than it allows to look up their color profiles on every display change, so every app would stutter. Keep working on a display you have, or end one you no longer need with end_display."
    );
}

/// r30 to r34 of the ten-agent benchmark: a VM with one screen, no
/// helper and 16 records fit 9 displays online, 8 of them Agent
/// Displays every agent was still using. The two agents refused heard
/// only to keep working on a display they didn't have.
#[test]
fn a_refusal_says_who_holds_the_room_and_what_raises_it() {
    let state = ColorState {
        records: Some(16),
        helper_ready: false,
    };
    assert_eq!(state.most_online(), Some(9));
    assert_eq!(state.allows(9, 0, 0), Budget::Refuse);
    assert_eq!(state.more_with_helper(), Some(22));
    let room = Room {
        working: 8,
        with_helper: state.more_with_helper(),
        ..Room::default()
    };
    let text = refusal(9, &Refused::default(), &[], &room);
    assert!(
        text.contains("8 of them are Agent Displays agent sessions are using."),
        "{text}"
    );
    // Only an empty display frees its room by itself (ADR 0004).
    assert!(text.contains(
        "makes room once the session ends it with end_display or disconnects with no window left on it; one with windows left waits for the user's review."
    ));
    assert!(text.contains("with it, 22 displays fit online"), "{text}");
    assert!(
        text.contains("Smooth Display Changes in Agent Screen Settings, under Agent Displays.")
    );
    assert!(text.ends_with("call create_display again in a few minutes, once a display has gone."));
    assert!(text.is_ascii(), "English only: {text}");

    // Review Displays are named with what ends them; with the helper
    // set up, nothing is said of it.
    let ready = ColorState {
        helper_ready: true,
        ..state
    };
    assert_eq!(ready.more_with_helper(), None);
    let mut room = Room::default();
    room.count(5, "Codex · mail".into(), Holds::Session);
    room.count(23, "Claude · build".into(), Holds::Review);
    let text = refusal(3, &Refused::default(), &[], &room);
    assert!(text.contains("1 of them is an Agent Display an agent session is using."));
    assert!(text.contains(
        "1 has ended and goes once no window is left on it; to make room sooner, ask the user to finish reviewing display 23 (\"Claude · build\") in Agent Screen."
    ));
    assert!(!text.contains("helper"), "{text}");
}

/// Parallel calls can fill the budget before any display joins a
/// session: the refusal still says to try again.
#[test]
fn a_refusal_counts_displays_being_made() {
    let room = Room {
        making: 2,
        ..Room::default()
    };
    let text = refusal(9, &Refused::default(), &[], &room);
    assert!(text.contains("2 of them are still being made."));
    assert!(text.ends_with("once a display has gone."), "{text}");
    // Nothing a session holds: no retry is promised.
    let text = refusal(9, &Refused::default(), &[], &Room::default());
    assert!(!text.contains("again"), "{text}");
}

/// Peek's display and the Transit Display have no session: no
/// session's end frees them, so the refusal leaves them out.
#[test]
fn only_owned_live_and_ended_displays_hold_room() {
    assert_eq!(Holds::of(false, true, true), Some(Holds::Session));
    assert_eq!(Holds::of(false, true, false), None);
    assert_eq!(Holds::of(false, false, true), None);
    assert_eq!(Holds::of(true, false, true), Some(Holds::Review));
    assert_eq!(Holds::of(true, false, false), Some(Holds::Review));
}

#[test]
fn most_online_waits_for_the_first_count() {
    let state = ColorState {
        records: None,
        helper_ready: false,
    };
    assert_eq!(state.most_online(), None);
    assert_eq!(state.more_with_helper(), None);
}

/// 45 records, no helper: 10 ms a display, so 4 displays online fit
/// and a fifth doesn't.
fn four_fit() -> ColorState {
    ColorState {
        records: Some(45),
        helper_ready: false,
    }
}

/// Parallel `create_display` calls each passed the budget before any
/// of their displays was online, and a run ended with 10 Agent Displays
/// plus the main screen (#477).
#[test]
fn displays_being_made_count_toward_the_budget() {
    let state = four_fit();
    let making = Making::default();
    // The main screen alone: 3 Agent Displays fit beside it.
    let slots: Vec<Slot> = (1..=3)
        .map(|serial| {
            assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Allow);
            making.reserve(serial)
        })
        .collect();
    assert_eq!(making.counted(1, &[]), 4);
    assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Refuse);
    drop(slots);
    assert_eq!(making.counted(1, &[]), 1);
}

/// The limit counts every display online, the main screen included.
#[test]
fn the_main_screen_counts_toward_the_budget() {
    let state = four_fit();
    let making = Making::default();
    let _first = making.reserve(1);
    let _second = making.reserve(2);
    // Main screen plus two being made: one more fits.
    assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Allow);
    // With a second user screen it doesn't.
    assert_eq!(state.allows(making.counted(2, &[]), 0, 0), Budget::Refuse);
}

#[test]
fn a_failed_creation_releases_its_slot() {
    let state = four_fit();
    let making = Making::default();
    let _held: Vec<Slot> = (1..=2).map(|serial| making.reserve(serial)).collect();
    let failed = making.reserve(3);
    assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Refuse);
    // macOS made nothing; the slot goes with the attempt.
    drop(failed);
    assert_eq!(making.counted(1, &[]), 3);
    assert_eq!(state.allows(making.counted(1, &[]), 0, 0), Budget::Allow);
}

/// macOS lists a display before its creation returns: it counts once.
#[test]
fn a_display_online_while_being_made_counts_once() {
    let making = Making::default();
    let _slot = making.reserve(7);
    assert_eq!(making.counted(1, &[]), 2);
    assert_eq!(making.counted(2, &[7]), 2);
    // Another instance's display, of another serial, counts on its own.
    assert_eq!(making.counted(3, &[10_007]), 4);
}

#[test]
fn reservations_from_many_threads_all_count_and_all_release() {
    let making = Making::default();
    let barrier = Arc::new(std::sync::Barrier::new(10));
    let threads: Vec<_> = (0..10u32)
        .map(|serial| {
            let (making, barrier) = (making.clone(), barrier.clone());
            #[expect(
                clippy::disallowed_methods,
                reason = "unit test verifies Making's concurrent reservation synchronization across threads"
            )]
            std::thread::spawn(move || {
                let slot = making.reserve(serial);
                barrier.wait();
                let seen = making.counted(1, &[]);
                barrier.wait();
                drop(slot);
                seen
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().ok(), Some(11));
    }
    assert_eq!(making.counted(1, &[]), 1);
}

/// A display is online a moment before it joins its session, Peek or the
/// spares: it still counts as being made, though the budget counts it
/// once.
#[test]
fn pending_counts_a_display_online_before_it_joins() {
    let making = Making::default();
    let slot = making.reserve(7);
    assert_eq!(making.counted(2, &[7]), 2);
    assert_eq!(making.pending(), 1);
    drop(slot);
    assert_eq!(making.pending(), 0);
}

/// An ended display may be empty and about to go: the refusal says it
/// goes by itself, and asks the user only to make room sooner.
#[test]
fn an_ended_display_is_not_said_to_wait_for_the_user_alone() {
    let mut room = Room::default();
    room.count(23, "Claude · build".into(), Holds::Review);
    let text = refusal(9, &Refused::default(), &[], &room);
    assert!(text.contains("goes once no window is left on it"), "{text}");
    assert!(text.ends_with("once a display has gone."), "{text}");
}

/// The total counts displays being made once: the message says so
/// rather than adding them again.
#[test]
fn a_refusal_counts_a_display_being_made_once() {
    let making = Making::default();
    let slot = making.reserve(7);
    // One screen online, one display being made, not online yet.
    let room = Room {
        making: making.pending(),
        ..Room::default()
    };
    let text = refusal(making.counted(1, &[]), &Refused::default(), &[], &room);
    assert!(
        text.starts_with("This Mac has 2 displays online or being made,"),
        "{text}"
    );
    assert!(text.contains(" 1 of them is still being made."), "{text}");
    // Online now, before it joins: the same total, the same words.
    let again = refusal(making.counted(2, &[7]), &Refused::default(), &[], &room);
    assert_eq!(again, text);
    drop(slot);
    let after = refusal(2, &Refused::default(), &[], &Room::default());
    assert!(
        after.starts_with("This Mac has 2 displays online,"),
        "{after}"
    );
}

/// Two live displays on the frozen old side, no spare: ending one frees
/// nothing until the other is done (ADR 0026), and the refusal says so.
#[test]
fn a_refusal_says_the_frozen_side_goes_together() {
    let room = Room {
        working: 2,
        frozen: true,
        ..Room::default()
    };
    let text = refusal(3, &Refused::default(), &[], &room);
    assert!(
        text.contains("go only together, once none there is in use."),
        "{text}"
    );
    let thawed = refusal(
        3,
        &Refused::default(),
        &[],
        &Room {
            frozen: false,
            ..room
        },
    );
    assert!(!thawed.contains("together"), "{thawed}");
}
