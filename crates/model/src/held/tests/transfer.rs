use super::*;

#[test]
fn hand_over_moves_it_and_both_sessions_hear() {
    let mut d = two_sessions();
    d.get_mut(7).unwrap().started.insert(30);
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    let held = d.held_by(8, wechat(1), Some(7)).unwrap();
    let (_, mut rx) = d.request_window(8, named(1), Some(held)).unwrap();
    // The user's Hand Over: the waiting place_window moves it, so the
    // model asks the platform for nothing here.
    assert_eq!(
        d.answer(8, Kind::Window, None, Answer::Give, crate::test_instant()),
        Ok(vec![])
    );
    assert_eq!(
        rx.try_recv().unwrap(),
        Some(Resolution::HandedOver(named(1)))
    );
    let moved = d.transfer(7, 8, wechat(1)).unwrap();
    assert_eq!(moved.record.origin, Origin::Placed);
    assert_eq!(d.get(8).unwrap().records[&1].origin, Origin::Placed);
    let holder = d.get(7).unwrap();
    assert!(!holder.records.contains_key(&1));
    assert!(holder.given.contains(&1));
    // The holder's app's window is no longer its own anywhere.
    assert!(!holder.is_stray(wechat(1), false));
    assert!(!d.owned_elsewhere(8, wechat(1)));
    assert_eq!(d.held_by(8, wechat(1), None), None);
    // Asking for it back is the same request the other way.
    assert_eq!(d.held_by(7, wechat(1), Some(8)).map(|h| h.display), Some(8));
}

#[test]
fn a_takeover_on_the_holder_still_lets_the_user_hand_it_over() {
    let mut d = two_sessions();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    d.begin_takeover(7);
    let held = d.held_by(8, wechat(1), Some(7)).unwrap();
    let (_, mut rx) = d.request_window(8, named(1), Some(held)).unwrap();
    d.answer(8, Kind::Window, None, Answer::Give, crate::test_instant())
        .unwrap();
    assert!(matches!(
        rx.try_recv().unwrap(),
        Some(Resolution::HandedOver(_))
    ));
    assert!(d.transfer(7, 8, wechat(1)).is_ok());
    assert!(d.get(7).unwrap().takeover, "the Takeover goes on");
}

#[test]
fn hand_over_moves_a_window_out_of_review() {
    let mut d = two_sessions();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    d.end(7, EndReason::Finished);
    let held = d.held_by(8, wechat(1), Some(7)).unwrap();
    assert_eq!(held.place, Place::Review);
    d.transfer(held.display, 8, wechat(1)).unwrap();
    assert!(d.get(7).unwrap().records.is_empty());
    assert!(d.get(8).unwrap().records.contains_key(&1));
}

#[test]
fn an_instruction_moves_it_only_when_it_names_the_app() {
    let names = ["WeChat", "微信", "com.tencent.xinWeChat"];
    assert!(names_window("give the WeChat window to Codex", &names));
    assert!(names_window("Take wechat.", &names));
    assert!(names_window("把微信给它", &names));
    assert!(names_window("use com.tencent.xinWeChat", &names));
    assert!(!names_window("go ahead", &names));
    assert!(!names_window("take my browser", &names));
    assert!(!names_window("wechatty", &names));
    // Whole words only: a name inside another word names nothing.
    assert!(!names_window("check my email", &["Mail", "com.apple.mail"]));
    assert!(names_window("check my mail", &["Mail"]));
    assert!(!names_window("search for flights", &["Arc"]));
    assert!(!names_window(
        "show the error messages",
        &["Message", "Messenger"]
    ));
    // A name of several words counts only whole and in order.
    assert!(names_window(
        "open visual studio code",
        &["Visual Studio Code"]
    ));
    assert!(!names_window("open the studio", &["Visual Studio Code"]));
    // Titles aren't names: the window titled New Tab isn't named.
    assert!(!names_window(
        "open a new tab",
        &["Safari", "com.apple.Safari"]
    ));
    // A one-letter name matches nothing.
    assert!(!names_window("a window", &["A", " "]));
}

#[test]
fn a_handover_to_the_holder_still_returns_to_the_user() {
    let mut d = two_sessions();
    let ticket = d
        .hand_over(7, wechat(1), &Authority::User, Some(home()))
        .unwrap();
    assert!(d.commit_hand_over(7, &ticket, None));
    let moved = d.transfer(7, 8, wechat(1)).unwrap();
    assert_eq!(moved.record.origin, Origin::HandedOver);
    let record = &d.get(8).unwrap().records[&1];
    assert_eq!(record.home, Some(home()));
    assert!(d.get(7).unwrap().handovers().is_empty());
    // When the asker stops, it goes home to the user, not to the holder.
    d.end(8, EndReason::Finished);
    assert_eq!(d.handovers_at_end(8), vec![wechat(1)]);
}

#[test]
fn a_failed_move_puts_both_records_back() {
    let mut d = two_sessions();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    d.get_mut(7)
        .unwrap()
        .set_disposition(wechat(1), crate::model::Disposition::Keep);
    let before = d.get(7).unwrap().records[&1].clone();
    let moved = d.transfer(7, 8, wechat(1)).unwrap();
    d.undo_transfer(moved);
    assert_eq!(d.get(7).unwrap().records.get(&1), Some(&before));
    assert!(d.get(7).unwrap().given.is_empty());
    assert!(!d.get(8).unwrap().records.contains_key(&1));
}

#[test]
fn a_failed_move_marked_by_a_regather_still_puts_both_records_back() {
    let mut d = two_sessions();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    let before = d.get(7).unwrap().records[&1].clone();
    let moved = d.transfer(7, 8, wechat(1)).unwrap();
    // A regather on display 8 marks the window while the move runs.
    d.mark_left_on(8, 1, true);
    d.undo_transfer(moved);
    assert_eq!(d.get(7).unwrap().records.get(&1), Some(&before));
    assert!(!d.get(8).unwrap().records.contains_key(&1));
}

#[test]
fn no_display_of_the_holders_session_takes_a_given_window_back() {
    // The holder started the app on display 9 and moved its window to
    // display 7 (ADR 0016): 9 still has the app's pid.
    let mut d = holder_with_two_displays();
    d.get_mut(9).unwrap().started.insert(30);
    d.get_mut(9)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    d.move_between(9, 7, wechat(1), true).unwrap();
    d.transfer(7, 8, wechat(1)).unwrap();
    let other = d.get(9).unwrap();
    assert!(!other.is_stray(wechat(1), false), "not 9's stray");
    assert!(!other.holds(wechat(1)));
    assert!(!d.owned_elsewhere(8, wechat(1)));
    // Once the window reaches the user's screen, no holder is named.
    d.get_mut(8).unwrap().forget(1);
    assert_eq!(d.held_by(8, wechat(1), None), None);
}

#[test]
fn a_given_window_stays_given_when_the_holder_ends_its_display() {
    let mut d = holder_with_two_displays();
    d.get_mut(7).unwrap().started.insert(30);
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    d.transfer(7, 8, wechat(1)).unwrap();
    // The holder ends display 7 with end_display: its apps go to 9.
    assert!(d.end(7, EndReason::Finished));
    let next = d.get(9).unwrap();
    assert!(next.started.contains(&30));
    assert!(!next.is_stray(wechat(1), false));
    assert!(!next.holds(wechat(1)));
}

#[test]
fn hand_over_after_the_holder_sent_a_handover_home_is_the_users() {
    let mut d = two_sessions();
    let ticket = d
        .hand_over(7, wechat(1), &Authority::User, Some(home()))
        .unwrap();
    assert!(d.commit_hand_over(7, &ticket, None));
    assert!(d.held_by(8, wechat(1), Some(7)).is_some());
    // The holder ends while the card is open: its Handover goes home
    // as Take Back sends it.
    assert!(d.end(7, EndReason::Finished));
    for target in d.handovers_at_end(7) {
        d.give_back(7, target).unwrap();
    }
    // On the user's screen it is theirs: no holder, and the user's Hand
    // Over makes it a Handover with its return location again.
    assert_eq!(d.held_by(8, wechat(1), None), None);
    let ticket = d
        .hand_over(8, wechat(1), &Authority::User, Some(home()))
        .unwrap();
    assert!(d.commit_hand_over(8, &ticket, None));
    let record = &d.get(8).unwrap().records[&1];
    assert_eq!(
        (record.origin, record.home.clone()),
        (Origin::HandedOver, Some(home()))
    );
    // A display swept away since says so plainly.
    d.remove(7);
    let gone = d.transfer(7, 8, wechat(2)).unwrap_err();
    assert!(gone.contains("closed while the user decided"), "{gone}");
}

#[test]
fn hand_over_of_a_users_window_another_session_took_meanwhile_moves_nothing() {
    let mut d = two_sessions();
    let (_, mut rx) = d.request_window(8, named(1), None).unwrap();
    // While the card is open, display 7's session places the window.
    d.get_mut(7).unwrap().claim(wechat(1), Origin::Placed, None);
    assert_eq!(
        d.answer(8, Kind::Window, None, Answer::Give, crate::test_instant()),
        Ok(vec![])
    );
    assert_eq!(rx.try_recv().unwrap(), Some(Resolution::Claimed));
    assert!(!d.get(8).unwrap().records.contains_key(&1));
    // The asker asks again, naming the session that has it.
    assert_eq!(d.held_by(8, wechat(1), Some(7)).map(|h| h.display), Some(7));
}

#[test]
fn transfer_refuses_the_sessions_own_display_and_an_ended_asker() {
    let mut d = two_sessions();
    assert!(d.transfer(8, 8, wechat(1)).is_err());
    d.end(8, EndReason::Finished);
    assert!(d.transfer(7, 8, wechat(1)).is_err());
}

#[test]
fn takeover_blocks_session_moves_and_grants_while_shifting_windows_once() {
    use crate::arrangement::ReparkState;
    use crate::viewer_press::{dragged_window_origin, rebase_grab_for_display};

    let mut d = two_sessions();
    d.add(
        10,
        "Agent Screen 4".into(),
        (1280.0, 800.0),
        Some(owner("holder", "Claude Code", "Second workspace", 1)),
        (),
    );
    d.sessions.get_mut("holder").unwrap().access.grant_all();
    let rec_win = wechat(41);
    let user_win = wechat(43);
    let sheet_win = WindowTarget {
        pid: 900,
        window_id: 42,
    };
    d.claim_on(7, rec_win, Origin::Placed, None);

    // User begins Takeover on display 7: Window Authorization grant hand-overs
    // onto 7 and same-session `move_between` off 7 are both refused.
    d.begin_takeover(7);
    assert_eq!(
        d.may_hand_over(7, user_win, &Authority::Grant { bundle_id: None }),
        Err(Refusal::Takeover)
    );
    assert!(d.move_between(7, 10, rec_win, true).is_err());

    let user_rect = Rect::new(0.0, 0.0, 2560.0, 1440.0);
    let old_7 = Rect::new(2560.0, -800.0, 1280.0, 800.0);
    let new_7 = Rect::new(3840.0, -800.0, 1280.0, 800.0);
    // Display 8 moves into `old_7`'s slot before AX shifts `rec_win`;
    // `held_by_bounds_at` still attributes `rec_win` to display 7, and
    // `move_between` off 7 remains blocked by Takeover.
    let displays_mid_move = [
        (1, user_rect, false),
        (7, new_7, true),
        (8, old_7, true),
        (10, Rect::new(5120.0, -800.0, 1280.0, 800.0), true),
    ];
    let rec_frame = Rect::new(2660.0, -700.0, 500.0, 400.0);
    let sheet_frame = Rect::new(2740.0, -640.0, 320.0, 200.0);
    assert_eq!(
        d.held_by_bounds_at(8, rec_win, &rec_frame, &displays_mid_move, 1_000)
            .map(|h| h.display),
        Some(7)
    );
    assert!(d.move_between(7, 10, rec_win, true).is_err());

    let mut repark = ReparkState::default();
    repark.note_adopted(7, old_7);
    let owners = d.recorded_owners();
    let (gen1, _) = repark.begin(&[7]).unwrap();
    assert_eq!(repark.begin(&[7]), None);

    let (shifts, _) = repark.plan_shifts(
        gen1,
        &[7],
        &[(7, new_7)],
        &[user_rect],
        &[
            (rec_win, rec_frame, owners.get(&rec_win.window_id).copied()),
            (
                sheet_win,
                sheet_frame,
                owners.get(&sheet_win.window_id).copied(),
            ),
        ],
    );
    assert_eq!(
        shifts,
        vec![
            (rec_win, Rect::new(3940.0, -700.0, 500.0, 400.0)),
            (sheet_win, Rect::new(4020.0, -640.0, 320.0, 200.0)),
        ]
    );
    assert!(repark.finish_with_failures(gen1, &[]).0);

    let (gen2, _) = repark.begin(&[7]).unwrap();
    let (shifts2, _) = repark.plan_shifts(
        gen2,
        &[7],
        &[(7, new_7)],
        &[user_rect],
        &[
            (rec_win, Rect::new(3940.0, -700.0, 500.0, 400.0), Some(7)),
            (sheet_win, Rect::new(4020.0, -640.0, 320.0, 200.0), None),
        ],
    );
    assert!(shifts2.is_empty());
    assert!(!repark.finish_with_failures(gen2, &[]).0);
    assert_eq!(
        d.may_hand_over(7, user_win, &Authority::Grant { bundle_id: None }),
        Err(Refusal::Takeover)
    );

    // An active Viewer title-bar drag during the move rebases onto `new_7`.
    let (rf, rfrom, rto, rarea) = rebase_grab_for_display(
        rec_frame,
        (2760.0, -685.0),
        (3840.0 + 250.0, -800.0 + 145.0),
        old_7,
        new_7,
    );
    assert_eq!(
        dragged_window_origin(rf, rfrom, rto, rarea),
        (3840.0 + 150.0, -800.0 + 130.0)
    );
}

#[test]
fn stranded_window_on_review_display_transfers_and_undoes_cleanly() {
    let mut d = Displays::<()>::default();
    d.add(
        7,
        "d7".into(),
        (1440.0, 900.0),
        Some(owner("s1", "Claude Code", "Mail", 1)),
        (),
    );
    d.add(
        8,
        "d8".into(),
        (1600.0, 1000.0),
        Some(owner("s1", "Claude Code", "Mail", 1)),
        (),
    );
    let w = WindowTarget {
        pid: 42,
        window_id: 469_635,
    };
    let saved_home = home();
    d.claim_on(7, w, Origin::HandedOver, Some(saved_home.clone()));
    assert!(d.end(7, EndReason::Finished));
    // Simulate a failed handover return that left `w` marked returned and
    // unrecorded while physically still parked on Review Display 7 (#414).
    let _ = d.give_back(7, w);
    assert!(d.get(7).unwrap().returned.contains(&w.window_id));
    assert!(!d.get(7).unwrap().holds(w));

    // Strict transfer still refuses without physical-presence confirmation.
    assert!(d.transfer(7, 8, w).is_err());

    // Confirmed stranded Review Display transfer succeeds (even for the same
    // session that ended display 7), clears returned, and preserves exact
    // Origin::HandedOver AND original home from `returned_records`.
    let moved = d
        .transfer_stranded_on_review(7, 8, w)
        .expect("stranded review transfer");
    assert!(!d.get(7).unwrap().returned.contains(&w.window_id));
    let transferred = &d.get(8).unwrap().records[&w.window_id];
    assert_eq!(transferred.origin, Origin::HandedOver);
    assert_eq!(transferred.home.as_ref(), Some(&saved_home));

    // Rolling back restores `7.returned` and `7.returned_records`, and
    // removes the provisional record on 8.
    d.undo_transfer(moved);
    assert!(d.get(7).unwrap().returned.contains(&w.window_id));
    assert_eq!(
        d.get(7)
            .unwrap()
            .returned_records
            .get(&w.window_id)
            .and_then(|r| r.home.as_ref()),
        Some(&saved_home)
    );
    assert!(!d.get(8).unwrap().records.contains_key(&w.window_id));

    // A previously Launched or Found window marked returned on `from`
    // transfers as Origin::Placed (ADR 0017), even if another ended display
    // holds a stale HandedOver record for the same window id, and rolling
    // back restores `from`'s exact original origin into `returned_records`.
    d.add(
        10,
        "d10".into(),
        (1280.0, 800.0),
        Some(owner("s3", "Claude Code", "Stale", 3)),
        (),
    );
    for (idx, orig) in [Origin::Placed, Origin::Launched, Origin::Found]
        .into_iter()
        .enumerate()
    {
        let sw = WindowTarget {
            pid: 42,
            window_id: 469_636 + u32::try_from(idx).unwrap(),
        };
        d.claim_on(10, sw, Origin::HandedOver, Some(saved_home.clone()));
        let _ = d.end(10, EndReason::Finished);
        d.claim_on(7, sw, orig, None);
        let _ = d.give_back(7, sw);
        let moved_sw = d
            .transfer_stranded_on_review(7, 8, sw)
            .expect("stranded non-handover transfer");
        let rec_sw = &d.get(8).unwrap().records[&sw.window_id];
        assert_eq!(rec_sw.origin, Origin::Placed);
        assert!(rec_sw.home.is_none());
        d.undo_transfer(moved_sw);
        assert_eq!(
            d.get(7)
                .unwrap()
                .returned_records
                .get(&sw.window_id)
                .map(|r| r.origin),
            Some(orig)
        );
    }

    // A live display with `returned` set is never bypassed even by the review helper.
    d.add(
        9,
        "d9".into(),
        (1280.0, 800.0),
        Some(owner("s2", "Codex", "Other", 2)),
        (),
    );
    d.get_mut(9).unwrap().returned.insert(w.window_id);
    assert!(d.transfer_stranded_on_review(9, 8, w).is_err());

    // If a different live display currently holds `w`, stranded review recovery
    // from ended display 7 must fail instead of stealing from live display 9.
    d.get_mut(9).unwrap().returned.remove(&w.window_id);
    d.claim_on(9, w, Origin::Placed, None);
    assert!(d.transfer_stranded_on_review(7, 8, w).is_err());
    assert!(d.get(9).unwrap().records.contains_key(&w.window_id));
}

#[test]
fn undo_transfer_does_not_restore_source_after_destination_take_back() {
    let mut d = two_sessions();
    d.get_mut(7)
        .unwrap()
        .claim(wechat(1), Origin::Launched, None);
    let moved = d.transfer(7, 8, wechat(1)).unwrap();
    // User takes the window back (or steps in on a reopened window) on `to`.
    d.give_back(8, wechat(1)).unwrap();
    d.undo_transfer(moved);
    assert!(!d.get(7).unwrap().records.contains_key(&1));
    assert!(d.get(7).unwrap().returned.contains(&1));
    assert!(!d.get(8).unwrap().records.contains_key(&1));
    assert!(d.get(8).unwrap().returned.contains(&1));
}

/// The user's own Hand Over proves the window for its new holder. A turn
/// that moves it on proves nothing there, and its return keeps what the
/// holder had.
#[test]
fn only_the_users_own_hand_over_between_sessions_proves_a_window() {
    let proven = |d: &Displays<()>, id| d.get(id).unwrap().proven_records().len();
    let w = wechat(1);
    for given in [true, false] {
        let mut d = two_sessions();
        d.prove_opened(7, &[w]);
        let mut moved = d.transfer(7, 8, w).unwrap();
        if given {
            d.prove_given(&mut moved);
        }
        assert_eq!(moved.record.proven, given);
        d.finish_transfer(&moved);
        assert_eq!(proven(&d, 8), usize::from(given));
        assert_eq!(proven(&d, 7), 0, "it let the window go");
        let onward = d.transfer(8, 7, w).unwrap();
        d.undo_transfer(onward);
        assert_eq!(proven(&d, 8), usize::from(given), "it never left");
    }
    // The move fails, and the holder has it as before.
    let mut d = two_sessions();
    d.prove_opened(7, &[w]);
    let mut moved = d.transfer(7, 8, w).unwrap();
    d.prove_given(&mut moved);
    d.undo_transfer(moved);
    assert_eq!((proven(&d, 7), proven(&d, 8)), (1, 0));
    // The user took it back meanwhile: nothing to prove any more.
    let mut moved = d.transfer(7, 8, w).unwrap();
    d.give_back(8, w);
    d.prove_given(&mut moved);
    assert_eq!(proven(&d, 8), 0);
    // Nor for a record made since.
    d.claim_on(8, w, Origin::Placed, None);
    d.prove_given(&mut moved);
    assert_eq!(proven(&d, 8), 0);
}
