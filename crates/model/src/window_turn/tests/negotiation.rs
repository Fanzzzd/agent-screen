use super::*;

#[test]
fn at_step_end_promise_yields_right_after_input_finishes() {
    let mut d = sessions();
    let w = 43;
    d.turns.call_start(7, Some(w), Call::Input, 1_000);
    d.turns.set_turn_with(
        7,
        w,
        30,
        "WeCom",
        Turn::Free,
        Promise {
            in_seconds: None,
            at_step_end: true,
        },
        Some("sending reply"),
        1_000,
    );
    d.turn_join_with_intent(w, 7, 30, "WeCom", 8, Intent::default(), 1_100);
    // Never cuts short the in-flight input call.
    assert_eq!(d.turn_next(w, 1_100), Next::Stay);
    assert_eq!(d.turn_entries(8, Some(w), 1_100)[0].eta, Some(0));

    // The moment the input call ends, yields immediately (no 30 s delay).
    d.turns.call_end(7, Some(w), Call::Input, 1_200);
    assert_eq!(d.turn_next(w, 1_200), Next::To(8, Why::Free));
}

#[test]
fn short_visit_jumps_in_between_steps_and_returns_automatically() {
    let mut d = sessions();
    let w = 44;
    // Holder 7 just touched the window 2 s ago (normally waits 30 s idle).
    d.turns.touch(7, w, 10_000);
    // Long waiter 8 joins first (120 s): must wait.
    d.turn_join_with_intent(
        w,
        7,
        30,
        "Outlook",
        8,
        Intent::from_raw(Some("long export"), Some(120)),
        11_000,
    );
    assert_eq!(d.turn_next(w, 12_000), Next::Stay);

    // Short waiter 9 joins (10 s <= 30 s): jumps in right between steps!
    d.turn_join_with_intent(
        w,
        7,
        30,
        "Outlook",
        9,
        Intent::from_raw(Some("1 click"), Some(10)),
        12_000,
    );
    assert_eq!(d.turn_next(w, 12_000), Next::To(9, Why::ShortVisit));

    // Holder's `want` names the actual next taker (`pick_waiter` picks short waiter 9).
    let holder_entries = d.turn_entries(7, Some(w), 12_000);
    assert_eq!(
        holder_entries[0]
            .want
            .as_ref()
            .and_then(|x| x.purpose.as_deref()),
        Some("1 click")
    );

    // Once long waiter 8 reaches the 60 s anti-starvation floor (71_000 ms),
    // short waiter 9 can no longer jump ahead and holder's `want` points to 8.
    d.turns.touch(7, w, 70_000);
    assert_eq!(d.turn_next(w, 71_000), Next::Stay);
    let starved_entries = d.turn_entries(7, Some(w), 71_000);
    assert_eq!(
        starved_entries[0]
            .want
            .as_ref()
            .and_then(|x| x.purpose.as_deref()),
        Some("long export")
    );

    // Reset time to before starvation (12_000 ms) so short visit 9 takes the window.
    assert_eq!(d.turn_next(w, 12_000), Next::To(9, Why::ShortVisit));

    // Never interrupts an in-flight input or read call.
    d.turns.call_start(7, Some(w), Call::Input, 12_000);
    assert_eq!(d.turn_next(w, 12_000), Next::Stay);
    d.turns.call_end(7, Some(w), Call::Input, 12_100);
    assert_eq!(d.turn_next(w, 12_100), Next::To(9, Why::ShortVisit));

    // Moving with ShortVisit records `away` back to 7 and adopts 9's purpose.
    d.turn_moved(w, 9, Why::ShortVisit, None, 12_100);
    assert_eq!(d.turns.slot(w).unwrap().away.as_ref().unwrap().from, 7);
    assert_eq!(d.turns.slot(w).unwrap().purpose.as_deref(), Some("1 click"));

    // Even while long waiter 8 IS STILL IN FLIGHT, finishing a ShortVisit
    // (`done` or display end) MUST return the window to holder 7, never hand
    // an actively-used window straight to long waiter 8.
    d.turns.set_turn(9, w, 30, "Outlook", Turn::Done);
    assert_eq!(d.turn_next(w, 12_300), Next::Back(7, Why::Done));
    assert_eq!(
        d.turn_on_end(w, d.turns.slot(w).unwrap(), 12_300),
        Next::Back(7, Why::End)
    );

    // Even when a short waiter jumps ahead of a long waiter on a Free
    // window (`Why::Free`), finishing the short visit returns to holder 7
    // before long waiter 8.
    let mut d2 = sessions();
    let w2 = 47;
    d2.turns.set_turn(7, w2, 30, "Outlook", Turn::Free);
    d2.turn_join_with_intent(
        w2,
        7,
        30,
        "Outlook",
        8,
        Intent::from_raw(Some("long export"), Some(120)),
        10_000,
    );
    d2.turn_join_with_intent(
        w2,
        7,
        30,
        "Outlook",
        9,
        Intent::from_raw(Some("quick check"), Some(10)),
        11_000,
    );
    assert_eq!(d2.turn_next(w2, 11_000), Next::To(9, Why::Free));
    d2.turn_moved(w2, 9, Why::Free, None, 11_000);
    assert!(
        d2.turns
            .slot(w2)
            .unwrap()
            .away
            .as_ref()
            .unwrap()
            .short_visit
    );
    d2.turns.set_turn(9, w2, 30, "Outlook", Turn::Done);
    assert_eq!(d2.turn_next(w2, 11_500), Next::Back(7, Why::Done));
}

#[test]
fn unclaimed_matured_promise_clears_when_holder_resumes_input_without_waiters() {
    let mut d = sessions();
    let w = 45;
    d.turns.set_turn_with(
        7,
        w,
        30,
        "Outlook",
        Turn::Free,
        Promise {
            in_seconds: Some(10),
            at_step_end: false,
        },
        Some("batch"),
        1_000,
    );
    // Promise matures at 11_000 ms with nobody waiting; holder starts fresh input at 20_000 ms.
    d.turns.call_start(7, Some(w), Call::Input, 20_000);
    d.turns.call_end(7, Some(w), Call::Input, 20_100);
    let slot = d.turns.slot(w).unwrap();
    assert_eq!(slot.yield_at_ms, None);
    assert!(!slot.at_step_end);
    // A long waiter arriving later at 21_000 ms must NOT immediately steal
    // the window with `why: free` from the stale unclaimed promise.
    d.turn_join_with_intent(
        w,
        7,
        30,
        "Outlook",
        8,
        Intent::from_raw(Some("later task"), Some(120)),
        21_000,
    );
    assert_eq!(d.turn_next(w, 21_000), Next::Stay);

    // Overlapping input calls while `at_step_end` is armed must NOT clear
    // `at_step_end` before the in-flight input finishes.
    let mut d2 = sessions();
    let w2 = 48;
    d2.turns.call_start(7, Some(w2), Call::Input, 1_000);
    d2.turns.set_turn_with(
        7,
        w2,
        30,
        "WeCom",
        Turn::Free,
        Promise {
            in_seconds: None,
            at_step_end: true,
        },
        None,
        1_050,
    );
    d2.turns.call_start(7, Some(w2), Call::Input, 1_100);
    d2.turn_join_with_intent(
        w2,
        7,
        30,
        "WeCom",
        8,
        Intent::from_raw(Some("long task"), Some(120)),
        1_150,
    );
    assert_eq!(d2.turn_next(w2, 1_150), Next::Stay);
    d2.turns.call_end(7, Some(w2), Call::Input, 1_200);
    assert_eq!(d2.turn_next(w2, 1_200), Next::Stay);
    d2.turns.call_end(7, Some(w2), Call::Input, 1_300);
    assert_eq!(d2.turn_next(w2, 1_300), Next::To(8, Why::Free));
}

#[test]
fn short_visit_promoted_during_normal_visit_returns_to_home_before_long_waiter() {
    let mut d = sessions();
    // `sessions()` has live displays 7 (A), 8 (B), 9 (C); add 10 (long waiter D).
    d.add(
        10,
        "Display 10".into(),
        (1280.0, 800.0),
        Some(owner("s4", "Cursor", "Long", 4)),
        (),
    );
    let w = 77;
    // Normal visit: A (7) frees the window and B (8, long waiter) takes it.
    d.turns.set_turn(7, w, 30, "Outlook", Turn::Free);
    d.turn_join_with_intent(
        w,
        7,
        30,
        "Outlook",
        8,
        Intent::from_raw(Some("batch export"), Some(90)),
        1_050,
    );
    assert_eq!(d.turn_next(w, 1_050), Next::To(8, Why::Free));
    d.turn_moved(w, 8, Why::Free, None, 1_100);
    assert!(!d.turns.slot(w).unwrap().away.as_ref().unwrap().short_visit);

    // While B holds A's window, long waiter D (10) joins first, then short waiter C (9).
    d.turn_join_with_intent(
        w,
        8,
        30,
        "Outlook",
        10,
        Intent::from_raw(Some("long sync"), Some(120)),
        2_000,
    );
    d.turn_join_with_intent(
        w,
        8,
        30,
        "Outlook",
        9,
        Intent::from_raw(Some("quick check"), Some(10)),
        2_100,
    );

    // `next_waiter` (used by Peek) picks short waiter C before 60 s starvation,
    // and switches to long waiter D once D has waited 60 s.
    let slot = d.turns.slot(w).unwrap();
    assert_eq!(d.next_waiter(slot, 2_200).map(|w| w.display), Some(9));
    assert_eq!(d.next_waiter(slot, 62_000).map(|w| w.display), Some(10));

    // B finishes (`free`): short waiter C jumps ahead of long waiter D.
    d.turns.set_turn(8, w, 30, "Outlook", Turn::Free);
    assert_eq!(d.turn_next(w, 3_000), Next::To(9, Why::Free));
    d.turn_moved(w, 9, Why::Free, None, 3_100);
    assert!(
        d.turns.slot(w).unwrap().away.as_ref().unwrap().short_visit,
        "short waiter promoted during a normal visit must mark the active away slot short_visit"
    );

    // When C finishes (`done`), the window returns to A (7), NOT long waiter D (10).
    d.turns.set_turn(9, w, 30, "Outlook", Turn::Done);
    assert_eq!(d.turn_next(w, 4_000), Next::Back(7, Why::Done));

    // Even with NO calls in flight, holder's `turns.want` and `next_waiter`
    // (Peek) agree on short-visit ordering and the 60 s starvation floor.
    let mut d2 = sessions();
    let w2 = 78;
    let _ = d2.turn_join_with_intent(
        w2,
        7,
        30,
        "Outlook",
        8,
        Intent::from_raw(Some("long export"), Some(120)),
        1_000,
    );
    let _ = d2.turn_join_with_intent(
        w2,
        7,
        30,
        "Outlook",
        9,
        Intent::from_raw(Some("quick check"), Some(10)),
        1_500,
    );
    d2.turns.leave_call(w2, 8, 1_100);
    d2.turns.leave_call(w2, 9, 1_600);
    let slot2 = d2.turns.slot(w2).unwrap();
    assert_eq!(d2.next_waiter(slot2, 2_000).map(|w| w.display), Some(9));
    let holder2 = d2.turn_entries(7, Some(w2), 2_000);
    assert_eq!(
        holder2[0].want.as_ref().and_then(|x| x.purpose.as_deref()),
        Some("quick check")
    );
    let slot2_starved = d2.turns.slot(w2).unwrap();
    assert_eq!(
        d2.next_waiter(slot2_starved, 62_000).map(|w| w.display),
        Some(8)
    );
    let holder2_starved = d2.turn_entries(7, Some(w2), 62_000);
    assert_eq!(
        holder2_starved[0]
            .want
            .as_ref()
            .and_then(|x| x.purpose.as_deref()),
        Some("long export")
    );
}
