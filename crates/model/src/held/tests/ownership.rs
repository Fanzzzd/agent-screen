use super::*;

#[test]
fn a_window_on_another_sessions_display_is_held_by_it() {
    let mut d = two_sessions();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    let held = d.held_by(8, wechat(1), Some(7)).unwrap();
    assert_eq!(
        held,
        Held {
            display: 7,
            label: "Claude Code · task B".into(),
            agent: "Claude Code".into(),
            place: Place::Display,
            status: None,
        }
    );
    // Not on the asker's own display, nor on one no session uses.
    assert_eq!(d.held_by(8, wechat(1), Some(8)), None);
    d.add(9, "peek".into(), (800.0, 600.0), None, ());
    assert_eq!(d.held_by(8, wechat(1), Some(9)), None);
    // A stray it recorded, on the user's screen, is held too, and the
    // card says it is on the user's screen.
    let stray = d.held_by(8, wechat(1), None).unwrap();
    assert_eq!((stray.display, stray.place), (7, Place::UserScreen));
    // A Review Display holds what is on it, the asker's own too.
    d.end(7, EndReason::Finished);
    assert_eq!(
        d.held_by(8, wechat(1), Some(7)).unwrap().place,
        Place::Review
    );
}

#[test]
fn a_review_displays_records_hold_nothing_on_the_users_screen() {
    let mut d = two_sessions();
    d.get_mut(7).unwrap().started.insert(30);
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    d.end(7, EndReason::Finished);
    // The window sits on the user's screen: it is theirs, not waiting
    // for review on display 7.
    assert_eq!(d.held_by(8, wechat(1), None), None);
    assert_eq!(d.held_by(8, wechat(2), None), None);
}

#[test]
fn the_request_names_the_asker_the_window_and_the_holder() {
    let mut d = two_sessions();
    let held = d.held_by(8, wechat(1), Some(7)).unwrap();
    let (_, _rx) = d.request_window(8, named(1), Some(held.clone())).unwrap();
    let asker = d.get(8).unwrap();
    assert_eq!(asker.label(), "Codex · task A");
    assert_eq!(asker.requests.window(), Some(&named(1)));
    assert_eq!(asker.requests.window_held(), Some(&held));
}

#[test]
fn keep_and_timeout_leave_the_window_with_its_holder() {
    let mut d = two_sessions();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    let held = d.held_by(8, wechat(1), Some(7)).unwrap();
    let (_, mut rx) = d.request_window(8, named(1), Some(held.clone())).unwrap();
    assert_eq!(
        d.answer(8, Kind::Window, None, Answer::Keep, crate::test_instant()),
        Ok(vec![])
    );
    assert_eq!(rx.try_recv().unwrap(), Some(Resolution::Declined));
    let (request, mut rx) = d.request_window(8, named(1), Some(held)).unwrap();
    let lifetime = d.get(8).unwrap().lifetime;
    assert!(d.end_window_request_in_lifetime(8, lifetime, request, Resolution::TimedOut));
    assert_eq!(rx.try_recv().unwrap(), Some(Resolution::TimedOut));
    let holder = d.get(7).unwrap();
    assert!(holder.records.contains_key(&1) && holder.given.is_empty());
    assert!(!d.get(8).unwrap().records.contains_key(&1));
}

#[test]
fn a_window_authorization_never_covers_another_sessions_window() {
    let mut d = two_sessions();
    d.access_mut(8).unwrap().grant_all();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    let grant = Authority::Grant {
        bundle_id: Some("com.tencent.xinWeChat".into()),
    };
    assert_eq!(
        d.may_hand_over(8, wechat(1), &grant),
        Err(Refusal::Elsewhere)
    );
    assert_eq!(
        d.may_hand_over(8, wechat(1), &Authority::Once),
        Err(Refusal::Elsewhere)
    );
    assert!(d.held_by(8, wechat(1), None).is_some());
}

#[test]
fn a_second_asker_hears_the_current_holder() {
    let mut d = two_sessions();
    d.add(
        10,
        "d10".into(),
        (800.0, 600.0),
        Some(owner("third", "Gemini", "task C", 3)),
        (),
    );
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    let first = d.held_by(10, wechat(1), Some(7)).unwrap();
    assert_eq!(first.display, 7);
    let moved = d.transfer(7, 8, wechat(1)).unwrap();
    // While the window moves, a second move waits.
    assert!(d.transfer(8, 10, wechat(1)).is_err());
    d.finish_transfer(&moved);
    // On answer, C's card looks again: Codex has it now, not task B.
    let now = d.held_by(10, wechat(1), Some(8)).unwrap();
    assert_eq!((now.display, now.label.as_str()), (8, "Codex · task A"));
    assert_ne!(now.display, first.display);
    assert!(d.transfer(8, 10, wechat(1)).is_ok());
}

#[test]
fn a_window_back_with_its_session_is_held_on_every_display_of_it() {
    // B (7, 9) has it, A (8) takes it, B gets it back by card, then B
    // moves it to its other display.
    let mut d = holder_with_two_displays();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    let away = d.transfer(7, 8, wechat(1)).unwrap();
    d.finish_transfer(&away);
    assert!(d.get(9).unwrap().given.contains(&1));
    let back = d.transfer(8, 7, wechat(1)).unwrap();
    d.finish_transfer(&back);
    assert!(d.get(7).unwrap().given.is_empty());
    assert!(d.get(9).unwrap().given.is_empty(), "the whole session");
    d.move_between(7, 9, wechat(1), true).unwrap();
    let other = d.get(9).unwrap();
    assert!(other.holds(wechat(1)) && other.given.is_empty());
    // Another session's grant can't take it from the user's screen.
    assert!(d.owned_elsewhere(8, wechat(1)));
}

#[test]
fn declined_and_timed_out_messages_name_the_holder() {
    let held = Held {
        display: 7,
        label: "Claude Code · Book flights".into(),
        agent: "Claude Code".into(),
        place: Place::Display,
        status: None,
    };
    let declined = declined_message("Chrome", &held);
    assert!(
        declined.contains("Claude Code · Book flights"),
        "{declined}"
    );
    let timed_out = timed_out_message("Chrome", 60.0, Some(&held));
    assert!(
        timed_out.contains("Claude Code · Book flights") && timed_out.contains("60 s"),
        "{timed_out}"
    );
    let review = Held {
        place: Place::Review,
        ..held
    };
    assert!(timed_out_message("Chrome", 60.0, Some(&review)).contains("waiting for their review"));
    assert!(!timed_out_message("Chrome", 60.0, None).contains("held by"));
}

#[test]
fn holder_status_distinguishes_idle_hung_and_dead_sessions_and_expires_after_grace() {
    let mut d = two_sessions();
    let target = wechat(1);
    d.get_mut(7)
        .unwrap()
        .claim(target, Origin::HandedOver, Some(home()));

    // 1. Idle session: call finished 40 minutes ago, connection still open.
    d.sessions.note_call_start("holder", 1_000);
    d.sessions.note_call_end("holder", 2_000);
    let idle_held = d
        .held_by_at(8, target, Some(7), 2_000 + 40 * 60_000)
        .unwrap();
    assert_eq!(
        idle_held.status.unwrap().liveness,
        Liveness::Idle { idle_secs: 2_400 }
    );

    // 2. Hung / long-running call in flight: started 45s ago, connection open.
    let t_call = 2_500_000;
    d.sessions.note_call_start("holder", t_call);
    let hung_held = d.held_by_at(8, target, Some(7), t_call + 45_000).unwrap();
    assert_eq!(
        hung_held.status.unwrap().liveness,
        Liveness::InFlight { busy_secs: 45 }
    );

    // 3. Disconnected session within grace period: reports closed connection,
    // allows reconnect within grace, and expires + returns Handovers after grace.
    let t_disc = t_call + 50_000;
    assert_eq!(d.connection_disconnected(1, t_disc), 1);
    assert_eq!(
        d.expire_disconnected(t_disc + 1_500, 2_000),
        Vec::<DisplayId>::new()
    );
    let disc_held = d.held_by_at(8, target, Some(7), t_disc + 1_500).unwrap();
    assert_eq!(
        disc_held.status.unwrap().liveness,
        Liveness::Disconnected {
            disconnected_secs: 1
        }
    );

    // Reconnecting within the grace period rebinds the display and keeps its Handover.
    assert_eq!(d.rebind_disconnected("holder", 9, t_disc + 1_800), vec![7]);
    assert_eq!(
        d.expire_disconnected(t_disc + 5_000, 2_000),
        Vec::<DisplayId>::new()
    );
    assert!(d.get(7).unwrap().is_live());
    assert_eq!(
        d.holder_status_at(7, t_disc + 5_000).unwrap().liveness,
        Liveness::Idle { idle_secs: 3 }
    );

    // Disconnecting again without reconnecting expires after grace and returns Handovers.
    let t_disc2 = t_disc + 6_000;
    assert_eq!(d.connection_disconnected(9, t_disc2), 1);
    assert_eq!(d.expire_disconnected(t_disc2 + 2_000, 2_000), vec![7]);
    assert_eq!(d.get(7).unwrap().ended, Some(EndReason::Disconnected));
    assert_eq!(d.handovers_at_end(7), vec![target]);
}

#[test]
fn two_sessions_asking_for_the_same_window_resolve_first_and_reprompt_second_with_holder() {
    let mut d = Displays::default();
    d.add(
        7,
        "d7".into(),
        (800.0, 600.0),
        Some(owner("s1", "Claude Code", "Draft reply", 1)),
        (),
    );
    d.add(
        8,
        "d8".into(),
        (800.0, 600.0),
        Some(owner("s2", "Codex", "Summarize chat", 2)),
        (),
    );
    d.sessions.note_call_start("s1", 1_000);
    d.sessions.note_call_end("s1", 2_000);

    let target = wechat(77);
    let (req1, mut rx1) = d.request_window(7, named(77), None).unwrap();
    let (req2, mut rx2) = d.request_window(8, named(77), None).unwrap();

    // User approves s1 first; s1 receives HandOver and claims the window.
    let effects1 = d
        .answer(
            7,
            Kind::Window,
            Some(req1),
            Answer::Give,
            crate::test_instant(),
        )
        .unwrap();
    assert_eq!(effects1.len(), 1);
    assert!(matches!(
        rx1.try_recv().unwrap(),
        Some(Resolution::HandedOver(_))
    ));
    d.get_mut(7)
        .unwrap()
        .claim(target, Origin::HandedOver, Some(home()));

    // User then clicks Give on s2's card: s2 gets Resolution::Claimed with no
    // silent transfer, and held_by_at names s1 so s2 re-prompts naming s1.
    let effects2 = d
        .answer(
            8,
            Kind::Window,
            Some(req2),
            Answer::Give,
            crate::test_instant(),
        )
        .unwrap();
    assert!(effects2.is_empty());
    assert_eq!(rx2.try_recv().unwrap(), Some(Resolution::Claimed));
    let now_held = d.held_by_at(8, target, Some(7), 12_000).unwrap();
    assert_eq!(now_held.label, "Claude Code · Draft reply");
    assert_eq!(
        now_held.status.unwrap().liveness,
        Liveness::Idle { idle_secs: 10 }
    );
}

#[test]
fn record_backed_ownership_holds_across_display_moves_and_active_takeover() {
    let mut d = two_sessions();
    let target = wechat(1);
    d.get_mut(7).unwrap().claim(target, Origin::Placed, None);
    // Display 7 enters Takeover, then a display reconfiguration transiently
    // places display 8's viewport over target's coordinates before AX
    // finishes shifting target with display 7.
    d.begin_takeover(7);
    assert!(d.get(7).unwrap().takeover);

    let displays = [
        (1, Rect::new(0.0, 0.0, 2560.0, 1440.0), false),
        (7, Rect::new(2560.0, -600.0, 800.0, 600.0), true),
        (8, Rect::new(3360.0, -600.0, 800.0, 600.0), true),
    ];
    let bounds_on_8 = Rect::new(3420.0, -520.0, 400.0, 300.0);
    // Even though `bounds_on_8` sits geometrically on display 8, the
    // centralized `effective_agent_display` / `held_by_bounds_at` rule
    // resolves ownership to display 7 everywhere (M4).
    assert_eq!(
        d.held_by_bounds_at(7, target, &bounds_on_8, &displays, 1_000),
        None
    );
    d.add(
        9,
        "Agent Screen 3".into(),
        (1280.0, 800.0),
        Some(owner("s3", "Observer", "Peek", 3)),
        (),
    );
    let held_raw = d
        .held_by_bounds_at(9, target, &bounds_on_8, &displays, 1_000)
        .expect("held by 7, not 8");
    assert_eq!(held_raw.display, 7);

    // `recorded_owners()` and `recorded_display_of()` share one tie-break (M4).
    let dup = wechat(99);
    d.get_mut(7).unwrap().claim(dup, Origin::Placed, None);
    d.get_mut(8).unwrap().claim(dup, Origin::Placed, None);
    assert_eq!(
        d.recorded_owners().get(&dup.window_id).copied(),
        d.recorded_display_of(dup.window_id)
    );

    let held = d
        .held_by_bounds_at(8, target, &bounds_on_8, &displays, 1_000)
        .expect("still held by 7");
    assert_eq!(held.display, 7);
    assert_eq!(held.place, Place::Display);
    assert!(d.get(7).unwrap().takeover);
}

#[test]
fn rebind_on_any_call_and_overlapping_connection_keep_session_displays_alive() {
    let mut d = two_sessions();
    let target = wechat(31);
    d.get_mut(7)
        .unwrap()
        .claim(target, Origin::HandedOver, Some(home()));

    // Case 1 (M1): connection 1 closes; reconnected client on connection 9
    // calls a non-create_display tool (`rebind_disconnected`) within grace.
    assert_eq!(d.connection_disconnected(1, 10_000), 1);
    assert_eq!(d.rebind_disconnected("holder", 9, 10_800), vec![7]);
    assert_eq!(
        d.expire_disconnected(13_000, 2_000),
        Vec::<DisplayId>::new()
    );
    assert!(d.get(7).unwrap().is_live());

    // Case 2 (ADR 0016): new MCP connection 11 speaks for `holder` BEFORE old
    // connection 9's close arrives (even if 9 speaks once more before closing).
    // Closing 9 moves display 7 to 11 instead of starting a grace timer.
    assert_eq!(
        d.rebind_disconnected("holder", 11, 14_000),
        Vec::<DisplayId>::new()
    );
    assert_eq!(
        d.rebind_disconnected("holder", 9, 14_100),
        Vec::<DisplayId>::new()
    );
    assert_eq!(d.connection_disconnected(9, 14_200), 0);
    assert_eq!(d.get(7).unwrap().disconnected_at_ms, None);
    assert_eq!(d.get(7).unwrap().owner.as_ref().unwrap().connection, 11);
    assert_eq!(
        d.expire_disconnected(20_000, 2_000),
        Vec::<DisplayId>::new()
    );
    assert!(d.get(7).unwrap().is_live());
}

#[test]
fn two_sessions_asking_for_window_held_by_another_session() {
    let mut d = two_sessions();
    d.add(
        9,
        "Agent Screen 3".into(),
        (1280.0, 800.0),
        Some(owner("s3", "Cursor", "Triage", 3)),
        (),
    );
    let target = wechat(88);
    d.get_mut(7)
        .unwrap()
        .claim(target, Origin::HandedOver, Some(home()));
    d.sessions.note_call_end("holder", 1_000);
    d.sessions.note_call_end("asker", 1_500);
    d.sessions.note_call_end("s3", 1_800);

    // Both `asker` (display 8) and `s3` (display 9) ask for `holder`'s window on 7.
    let held_for_b = d.held_by_at(8, target, Some(7), 2_000).unwrap();
    let held_for_c = d.held_by_at(9, target, Some(7), 2_000).unwrap();
    assert_eq!(held_for_b.display, 7);
    assert_eq!(held_for_c.display, 7);

    let (req_b, mut rx_b) = d
        .request_window(8, named(88), Some(held_for_b.clone()))
        .unwrap();
    let (req_c, mut rx_c) = d
        .request_window(9, named(88), Some(held_for_c.clone()))
        .unwrap();

    // User approves `asker` first; `decide_after_hand_over` confirms the
    // holder on 7 still matches `held_for_b`, so `asker` transfers 7 -> 8.
    let _ = d
        .answer(
            8,
            Kind::Window,
            Some(req_b),
            Answer::Give,
            crate::test_instant(),
        )
        .unwrap();
    assert!(matches!(
        rx_b.try_recv().unwrap(),
        Some(Resolution::HandedOver(_))
    ));
    let now_for_b = d
        .held_by_at(8, target, Some(7), 2_500)
        .map_or(NowState::Unheld::<()>, NowState::Held);
    assert_eq!(
        decide_after_hand_over(now_for_b, Some(&held_for_b)),
        HandOverAction::Transfer(d.held_by_at(8, target, Some(7), 2_500).unwrap())
    );
    assert!(d.transfer(7, 8, target).is_ok());

    // User then clicks Give on `s3`'s card (which named `holder` on display 7).
    // `decide_after_hand_over` compares `now` (display 8, `asker`) against
    // `held_for_c` (display 7, `holder`) and returns `AskAgain` naming `asker`.
    let _ = d
        .answer(
            9,
            Kind::Window,
            Some(req_c),
            Answer::Give,
            crate::test_instant(),
        )
        .unwrap();
    assert!(matches!(
        rx_c.try_recv().unwrap(),
        Some(Resolution::HandedOver(_))
    ));
    let now_for_c = d
        .held_by_at(9, target, Some(8), 3_000)
        .map_or(NowState::Unheld::<()>, NowState::Held);
    match decide_after_hand_over(now_for_c, Some(&held_for_c)) {
        HandOverAction::AskAgain(new_holder) => {
            assert_eq!(new_holder.display, 8);
            assert_eq!(new_holder.status.unwrap().session_key, "asker");
        }
        other => panic!("expected AskAgain naming asker, got {other:?}"),
    }
}

#[test]
fn timed_out_message_with_includes_mode_reason_and_card_location() {
    let held = Held {
        display: 7,
        label: "Claude Code · Mail".into(),
        agent: "Claude Code".into(),
        place: Place::Review,
        status: None,
    };
    let msg = timed_out_message_with(
        "Microsoft Outlook",
        60.0,
        Some(&held),
        crate::autonomy::Mode::Auto,
        Some(crate::autonomy::AskReason::ReviewWindowInAuto),
    );
    assert!(msg.contains("autonomy_mode: auto"), "{msg}");
    assert!(msg.contains("asks_because: review_window_in_auto"), "{msg}");
    assert!(msg.contains("menu bar icon"), "{msg}");
}
