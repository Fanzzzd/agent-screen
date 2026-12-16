use crate::epoch;
use agent_screen_model::held::{Place, names_window};
use agent_screen_model::model::{
    Displays, EndReason, Home, Origin, Owner as DisplayOwner, Rect, WindowTarget,
};
use agent_screen_model::new_window::{
    ACTION_WINDOW, LaunchMarks, Owner as NewOwner, Seen, adopts, another_may_have_made,
};
use agent_screen_model::window_turn::{
    Avail, Call, Holder, Intent, PURPOSE_MAX, Promise, Turn, Turns, Usage, avail_with_promise,
    clean_purpose,
};
use proptest::prelude::*;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// 3. ADR 0030: Window Turn availability & waiter invariants
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum TurnOp {
    Advance(u64),
    CallStart {
        display: u32,
        input: bool,
        display_wide: bool,
    },
    CallEnd {
        display: u32,
        input: bool,
        display_wide: bool,
    },
    SetTurn {
        display: u32,
        turn: Turn,
        in_secs: Option<u64>,
        at_step_end: bool,
    },
    Join {
        waiter: u32,
        expect_secs: Option<u64>,
    },
    LeaveCall {
        waiter: u32,
    },
    Prune,
}

fn turn_op() -> impl Strategy<Value = TurnOp> {
    let turn_val = prop_oneof![Just(Turn::Use), Just(Turn::Free), Just(Turn::Done)];
    prop_oneof![
        (0u64..=150_000).prop_map(TurnOp::Advance),
        (1u32..=3, any::<bool>(), any::<bool>()).prop_map(|(display, input, display_wide)| {
            TurnOp::CallStart {
                display,
                input,
                display_wide,
            }
        }),
        (1u32..=3, any::<bool>(), any::<bool>()).prop_map(|(display, input, display_wide)| {
            TurnOp::CallEnd {
                display,
                input,
                display_wide,
            }
        }),
        (
            1u32..=3,
            turn_val,
            prop::option::of(0u64..=5000),
            any::<bool>()
        )
            .prop_map(|(display, turn, in_secs, at_step_end)| TurnOp::SetTurn {
                display,
                turn,
                in_secs,
                at_step_end,
            }),
        (2u32..=4, prop::option::of(0u64..=5000)).prop_map(|(waiter, expect_secs)| {
            TurnOp::Join {
                waiter,
                expect_secs,
            }
        }),
        (2u32..=4).prop_map(|waiter| TurnOp::LeaveCall { waiter }),
        Just(TurnOp::Prune),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn window_turn_avail_respects_takeover_and_in_flight_input(
        turn in prop_oneof![Just(Turn::Use), Just(Turn::Free), Just(Turn::Done)],
        released in any::<bool>(),
        inputs in 0u32..=3,
        reads in 0u32..=3,
        last_input_ms in prop::option::of(0u64..=100_000),
        now_ms in 0u64..=100_000,
        takeover in any::<bool>(),
        grace in any::<bool>(),
    ) {
        let usage = Usage {
            inputs,
            reads,
            waits: 0,
            wait_since_ms: None,
            last_input_ms,
            last_touch_ms: None,
        };
        let holder = Holder { takeover, grace };
        let got = avail_with_promise(turn, &usage, released, None, false, holder, 30_000, now_ms);
        if inputs > 0 || grace {
            prop_assert_eq!(got, Avail::Busy);
        } else if takeover {
            prop_assert_eq!(got, Avail::User);
        } else if turn == Turn::Done {
            prop_assert_eq!(got, Avail::Keep);
        } else if turn == Turn::Free && released {
            prop_assert_eq!(got, Avail::Visit);
        }
    }

    #[test]
    fn window_turn_clean_purpose_is_bounded_and_normalized(
        chars in prop::collection::vec(any::<char>(), 0..=80),
    ) {
        let raw: String = chars.into_iter().collect();
        let has_non_ws = raw.chars().any(|c| !c.is_whitespace());
        match clean_purpose(&raw) {
            Some(clean) => {
                prop_assert!(has_non_ws);
                prop_assert!(!clean.is_empty());
                prop_assert!(clean.chars().count() <= PURPOSE_MAX);
                prop_assert_eq!(clean.trim(), clean.as_str());
                prop_assert!(!clean.contains("  "));
            }
            None => prop_assert!(!has_non_ws),
        }
    }

    #[test]
    fn window_turn_slot_keeps_unique_waiters_and_non_underflowing_usage(
        ops in prop::collection::vec(turn_op(), 1..=80),
    ) {
        let mut turns = Turns::default();
        let mut now = 1_000u64;
        let win = 42u32;
        turns.ensure_slot(win, 1, 100, "Notes");

        for op in ops {
            match op {
                TurnOp::Advance(ms) => now = now.saturating_add(ms),
                TurnOp::CallStart { display, input, display_wide } => {
                    let call = if input { Call::Input } else { Call::Read };
                    turns.call_start(display, (!display_wide).then_some(win), call, now);
                }
                TurnOp::CallEnd { display, input, display_wide } => {
                    let call = if input { Call::Input } else { Call::Read };
                    turns.call_end(display, (!display_wide).then_some(win), call, now);
                }
                TurnOp::SetTurn { display, turn, in_secs, at_step_end } => {
                    let promise = Promise {
                        in_seconds: in_secs,
                        at_step_end,
                    };
                    let _ = turns.set_turn_with(display, win, 100, "Notes", turn, promise, None, now);
                }
                TurnOp::Join { waiter, expect_secs } => {
                    let intent = Intent::from_raw(Some("check"), expect_secs);
                    let tok = turns.join_with_intent(win, 1, 100, "Notes", waiter, intent, now);
                    prop_assert_eq!(turns.waiter_token(win, waiter), Some(tok));
                }
                TurnOp::LeaveCall { waiter } => {
                    if let Some(tok) = turns.waiter_token(win, waiter) {
                        turns.leave_call_token(win, waiter, tok, now);
                    }
                }
                TurnOp::Prune => turns.prune(now),
            }

            if let Some(slot) = turns.slot(win) {
                // Every waiting display appears at most once in the line.
                let mut seen = BTreeSet::new();
                for w in &slot.waiters {
                    prop_assert!(seen.insert(w.display), "duplicate waiter {}", w.display);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 4. ADR 0007: New Window ownership & multi-launch marks
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn new_window_never_claims_agent_when_user_or_other_display_acted(
        driven in any::<bool>(),
        others in any::<bool>(),
        user in any::<bool>(),
        only_on in any::<bool>(),
        user_later in any::<bool>(),
    ) {
        let seen = Seen::from(driven, others, user, || only_on);
        if user || others {
            prop_assert_ne!(seen.owner(), NewOwner::Agent);
        }
        let updated = seen.with_user_now(user_later);
        if user || user_later {
            prop_assert_ne!(updated.owner(), NewOwner::Agent);
            prop_assert!(updated.ends_cold_start());
        }
        // `another_may_have_made` matches the disjunction of per-display flags.
        prop_assert_eq!(
            another_may_have_made(&[
                agent_screen_model::new_window::Other { for_app: false, shows_app: false },
                agent_screen_model::new_window::Other { for_app: others, shows_app: false },
            ]),
            others
        );
    }

    #[test]
    fn new_window_adopts_blocks_on_any_user_press_in_action_window(
        look_offset_ms in 0u64..=10_000,
        press_offsets_ms in prop::collection::vec(0u64..=10_000, 0..=8),
    ) {
        let acted = epoch();
        let look = acted + Duration::from_millis(look_offset_ms);
        let presses: Vec<Instant> = press_offsets_ms
            .iter()
            .map(|&ms| acted + Duration::from_millis(ms))
            .collect();
        let any_in_window = presses.iter().any(|&p| {
            p >= acted
                && (p <= look || p.saturating_duration_since(acted) <= ACTION_WINDOW)
        });
        let decision = adopts(acted, look, &presses);
        if any_in_window {
            prop_assert!(!decision, "adopted despite user press in window");
        }
    }

    #[test]
    fn launch_marks_refcount_multiple_launches_independently(
        hold_a_ms in 0u64..=20_000,
        hold_b_ms in 0u64..=20_000,
        check_ms in 0u64..=20_000,
    ) {
        let base = epoch();
        let mut marks = LaunchMarks::new();
        let t_a = base + Duration::from_millis(hold_a_ms);
        let t_b = base + Duration::from_millis(hold_b_ms);
        let a = marks.hold((1u32, 99i32), t_a);
        let b = marks.hold((1u32, 99i32), t_b);
        marks.release(a);
        let t_check = base + Duration::from_millis(check_ms);
        // Releasing A must not prematurely clear B's mark while B is still within LAUNCH_MARK_MAX.
        if t_check >= t_b && t_check < t_b + agent_screen_model::new_window::LAUNCH_MARK_MAX {
            prop_assert!(marks.marks((1, 99), t_check));
        }
        marks.release(b);
        prop_assert!(!marks.marks((1, 99), t_check));
    }
}

// ---------------------------------------------------------------------------
// 5. ADR 0017: Held Window transfer rollback & word-boundary matching
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn held_transfer_undo_restores_ownership_and_preserves_handover_origin(
        window_id in 10u32..=1000,
        pid in 100i32..=9999,
        from_handover in any::<bool>(),
        from_ended in any::<bool>(),
    ) {
        let mut displays = Displays::<()>::default();
        let owner_a = DisplayOwner {
            session_key: "sess-a".into(),
            client: "Claude".into(),
            title: "Task A".into(),
            connection: 1,
        };
        let owner_b = DisplayOwner {
            session_key: "sess-b".into(),
            client: "Codex".into(),
            title: "Task B".into(),
            connection: 2,
        };
        displays.add(1, "Agent Screen 1".into(), (1280.0, 800.0), Some(owner_a), ());
        displays.add(2, "Agent Screen 2".into(), (1280.0, 800.0), Some(owner_b), ());

        let target = WindowTarget { window_id, pid };
        let home = from_handover.then(|| Home {
            display: None,
            frame: Rect::new(10.0, 20.0, 600.0, 400.0),
            workspace: Some("2".into()),
            minimized: false,
            space: None,
        });
        let origin = if from_handover {
            Origin::HandedOver
        } else {
            Origin::Placed
        };
        displays
            .get_mut(1)
            .unwrap()
            .claim(target, origin, home.clone());
        if from_ended {
            // ClosedByUser leaves Handovers on the Review Display for dismissal/transfer.
            let _ = displays.end(1, EndReason::ClosedByUser);
        }

        // Display 2 sees Display 1 as the holder (Place::Review when ended, Place::Display when live).
        let held = displays.held_by(2, target, Some(1)).expect("display 1 holds window");
        prop_assert_eq!(held.display, 1);
        prop_assert_eq!(
            held.place,
            if from_ended { Place::Review } else { Place::Display }
        );
        // Display 1 never sees itself as holding when live.
        if !from_ended {
            prop_assert_eq!(displays.held_by(1, target, Some(1)), None);
        }

        let transfer = displays.transfer(1, 2, target).expect("transfer succeeds");
        // A user Handover stays a Handover with its original return location after transfer.
        if from_handover {
            prop_assert_eq!(transfer.record.origin, Origin::HandedOver);
            prop_assert_eq!(&transfer.record.home, &home);
        }
        prop_assert!(displays.get(2).unwrap().holds(target));
        prop_assert!(!displays.get(1).unwrap().holds(target));

        // Undoing the transfer restores exact ownership on both displays.
        displays.undo_transfer(transfer);
        prop_assert!(displays.get(1).unwrap().holds(target));
        prop_assert!(!displays.get(2).unwrap().holds(target));
    }

    #[test]
    fn names_window_rejects_short_names_and_partial_ascii_words(
        prefix in prop::collection::vec(b'a'..=b'z', 1..=4),
        suffix in prop::collection::vec(b'a'..=b'z', 1..=4),
        core in prop::collection::vec(b'a'..=b'z', 3..=6),
        short in prop::option::of(b'a'..=b'z'),
    ) {
        let prefix = String::from_utf8(prefix).unwrap();
        let suffix = String::from_utf8(suffix).unwrap();
        let core = String::from_utf8(core).unwrap();
        let short: String = short.map(char::from).into_iter().collect();
        // Names shorter than 2 alphanumeric characters never match.
        let short_phrase = format!("open {short} now");
        prop_assert!(!names_window(&short_phrase, &[&short]));
        // Whole-word boundary: gluing ASCII letters before/after prevents false match.
        let glued = format!("{prefix}{core}{suffix}");
        prop_assert!(!names_window(&glued, &[&core]));
        // Standalone whole word matches case-insensitively.
        let upper_phrase = format!("please use {}", core.to_uppercase());
        prop_assert!(names_window(&upper_phrase, &[&core]));
    }
}
