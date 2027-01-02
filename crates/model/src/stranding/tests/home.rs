use super::*;

#[test]
fn a_hidden_space_return_treats_zero_bounds_as_unreadable() {
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let zero = Some(Rect::default());
    assert!(landed_on_space(42, &[42], &[42], zero, &[main], true));
    assert!(!landed_on_space(42, &[42], &[42], zero, &[main], false));
    assert!(!landed_on_space(42, &[41], &[42], zero, &[main], true));
    assert!(!landed_on_space(42, &[42], &[41], zero, &[main], true));
}

#[test]
fn a_transit_sweep_needs_confirmed_empty_membership_when_bounds_are_missing() {
    let closed = || Some(false);
    assert!(!window_gone(None, || Some(vec![42]), closed));
    assert!(!window_gone(None, || None, closed));
    assert!(window_gone(None, || Some(vec![]), closed));
    let listed = Some(rect(10.0, 20.0, 600.0, 400.0));
    assert!(!window_gone(listed, || Some(vec![]), closed));
}

#[test]
fn an_ordered_out_handover_needs_positive_evidence_before_the_move() {
    let yes = || true;
    assert!(ordered_out_before_return(|| 0, yes, yes));
    assert!(!ordered_out_before_return(|| 1, yes, yes));
    assert!(!ordered_out_before_return(|| -1, yes, yes));
    assert!(!ordered_out_before_return(|| 0, || false, yes));
    assert!(!ordered_out_before_return(|| 0, yes, || false));
    let spaces = core::cell::Cell::new(0);
    assert!(!ordered_out_before_return(|| spaces.replace(1), yes, yes));
}

#[test]
fn a_window_ordered_out_during_a_failed_move_is_not_gone() {
    // It lost its bounds and its Spaces, and its app still has it.
    assert!(!window_gone(None, || Some(vec![]), || Some(true)));
    // The window server doesn't say.
    assert!(!window_gone(None, || Some(vec![]), || None));
}

#[test]
fn a_hidden_space_return_can_lose_its_bounds_after_a_verified_move() {
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let (target, space) = return_to(centered(), 1, &[main])
        .space_target(Some(42))
        .unwrap();
    let actual = rect(350.0, 190.0, 800.0, 600.0);
    assert!(target.ready_for_space(true, || landed(Some(actual), &[main])));
    assert!(landed_on_space(space, &[42], &[42], None, &[main], true));
    assert!(!landed_on_space(space, &[42], &[42], None, &[main], false));
    assert!(!landed_on_space(space, &[42], &[41], None, &[main], true));
    assert!(!landed_on_space(space, &[41], &[42], None, &[main], true));
    let hidden = screen(20, main.bounds, Agent);
    assert!(!landed_on_space(
        space,
        &[42],
        &[42],
        Some(actual),
        &[hidden],
        true
    ));
    assert!(!target.ready_for_space(true, || landed(None, &[main])));
}

#[test]
fn a_return_to_the_dock_accepts_a_safe_position_after_a_rejected_resize() {
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let destination = return_to(centered(), 1, &[main]).return_frame().unwrap();
    let mut actual = rect(2100.0, 50.0, 900.0, 650.0);
    let clear = |frame: Rect| users_only_at(frame.mid(), &[main]);
    let restored = destination.restore_docked(clear, |frame, allowed| {
        assert!(allowed());
        actual.x = frame.x;
        actual.y = frame.y;
        false // AXPosition succeeded, AXSize was rejected.
    });
    assert!(!restored);
    assert!(destination.may_release_docked(restored, || Some(actual), clear));
    let hidden = screen(20, rect(795.0, 500.0, 1200.0, 800.0), Agent);
    assert!(!destination.may_release_docked(
        restored,
        || Some(actual),
        |f| users_only_at(f.mid(), &[main, hidden])
    ));
    assert!(!destination.may_release_docked(restored, || Some(Rect::default()), clear));
}

#[test]
fn a_rejected_size_after_a_position_write_can_still_return_to_the_space() {
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let (target, _) = return_to(centered(), 1, &[main])
        .space_target(Some(42))
        .unwrap();
    let ReturnFrame::Placed(requested) = target else {
        panic!("expected a fallback for the missing screen");
    };
    // Chromium accepted the position but rejected the requested size (#167).
    let actual = rect(requested.x, requested.y, 900.0, 650.0);
    let written = actual == requested;
    assert!(!written);
    assert!(target.ready_for_space(written, || landed(Some(actual), &[main])));
    let hidden = screen(20, main.bounds, Agent);
    assert!(!target.ready_for_space(written, || landed(Some(actual), &[hidden])));
    assert!(!target.ready_for_space(written, || landed(None, &[main])));
}

#[test]
fn minimizing_does_not_authorize_a_stale_dock_fallback_or_its_retry() {
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let external = screen(2, main.bounds.offset(1500.0, 0.0), User);
    let back = return_to(restore_at(external, 1750.0, 350.0), 1, &[main]);
    let destination = back.return_frame().unwrap();
    let clear = |frame: Rect| users_only_at(frame.mid(), &[main]);
    let hidden = screen(20, main.bounds, Agent);
    let occupied = |frame: Rect| users_only_at(frame.mid(), &[hidden]);
    assert!(destination.may_write(clear));
    // An Agent Display took the chosen spot during minimization.
    let mut attempts = 0;
    assert!(!destination.restore_docked(occupied, |_, allowed| {
        attempts += 1;
        allowed()
    }));
    assert_eq!(attempts, 2);
    // The position passed, but the size and the retry see the new layout.
    let checks = core::cell::Cell::new(0);
    assert!(!destination.restore_docked(
        |frame| {
            let n = checks.get();
            checks.set(n + 1);
            if n == 0 {
                clear(frame)
            } else {
                occupied(frame)
            }
        },
        |_, allowed| allowed() && allowed()
    ));
    assert_eq!(checks.get(), 3);
    assert!(!destination.may_release_docked(false, || None, clear));
    assert!(!destination.may_release_docked(true, || None, occupied));
    assert!(destination.may_release_docked(true, || None, clear));
}

#[test]
fn a_launcher_window_keeps_its_source_across_the_move_before_handover() {
    let user = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let frame = rect(100.0, 80.0, 800.0, 600.0);
    let start = HomePosition::capture(frame, &[user], |_| None);
    // The user screen disappears while Accessibility moves the new window.
    let agent = screen(20, user.bounds, Agent);
    let home = start.home(None, false);
    let parked = Screen {
        bounds: agent.bounds.offset(2000.0, 0.0),
        ..agent
    };
    assert_eq!(
        unheld_home(home.display, home.frame, &[parked], |_| Some(7)),
        None
    );
    assert_eq!(return_to(home.placement(), 20, &[parked]), Return::Stay);
}

#[test]
fn a_space_fallback_rechecks_the_layout_before_writes_and_release() {
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let external = screen(2, main.bounds.offset(1500.0, 0.0), User);
    let back = return_to(restore_at(external, 1750.0, 350.0), 1, &[main]);
    let (target, _) = back.space_target(Some(42)).unwrap();
    let ReturnFrame::Placed(frame) = target else {
        panic!("an unplugged source requires a guarded fallback");
    };
    let hidden = screen(20, main.bounds, Agent);
    let may_write = |screens: &[Screen]| target.may_write(|f| users_only_at(f.mid(), screens));
    assert!(may_write(&[main]));
    assert!(!may_write(&[main, hidden]));
    assert!(!may_write(&[hidden]));
    assert!(!landed(Some(frame), &[hidden]));
    assert!(!landed(Some(frame), &[main, hidden]));
    assert!(landed(Some(frame), &[main]));
}

#[test]
fn a_drag_keeps_its_user_display_when_an_agent_display_takes_its_place_before_drop() {
    let user = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let frame = rect(100.0, 80.0, 800.0, 600.0);
    let start = HomePosition::capture(frame, &[user], |_| None);
    let moved = Screen {
        bounds: user.bounds.offset(1500.0, 0.0),
        ..user
    };
    let agent = screen(20, user.bounds, Agent);
    let drop_layout = [agent, moved];
    let home = start.home(None, false);
    assert_eq!(
        unheld_home(home.display, home.frame, &drop_layout, |_| Some(7)),
        None
    );
    assert_eq!(
        return_to(home.placement(), 1, &drop_layout),
        Return::Home {
            frame: frame.offset(1500.0, 0.0),
            screen: moved
        }
    );
}

#[test]
fn unplugging_a_display_preserves_a_surviving_space_at_a_safe_frame() {
    let external = screen(2, rect(0.0, 0.0, 1920.0, 1080.0), User);
    let frame = rect(100.0, 80.0, 800.0, 600.0);
    let home = crate::model::Home {
        display: home_display(frame, &[external], |_| None),
        frame,
        workspace: None,
        minimized: false,
        space: Some(42),
    };
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let back = return_to(home.placement(), 1, &[main]);
    let space = home.space_to_restore(&[41, 42]);
    assert_eq!(
        back.space_target(space),
        Some((ReturnFrame::Placed(rect(350.0, 190.0, 800.0, 600.0)), 42))
    );
    assert_eq!(back.space_target(home.space_to_restore(&[41])), None);
    assert_eq!(Return::Stay.space_target(space), None);
    assert_eq!(
        return_to(home.placement(), 2, &[external]).space_target(space),
        Some((ReturnFrame::Home(frame), 42))
    );
}

#[test]
fn a_spare_at_the_closed_lids_origin_cannot_claim_a_user_window() {
    let bounds = rect(0.0, 0.0, 1512.0, 982.0);
    let frame = rect(100.0, 80.0, 800.0, 600.0);
    let built_in = screen(1, bounds, User);
    let home = home_display(frame, &[built_in], |_| None);
    let spare = screen(736, bounds, Agent);
    assert_eq!(unheld_home(home, frame, &[spare], |_| Some(7)), None);
    let restore = Placement::Restore {
        frame,
        display: home,
    };
    assert_eq!(return_to(restore, 736, &[spare]), Return::Stay);
}

#[test]
fn only_the_original_still_unheld_agent_display_can_reclaim_a_window() {
    let original = screen(20, rect(2000.0, 0.0, 1280.0, 800.0), Agent);
    let frame = rect(2100.0, 80.0, 800.0, 600.0);
    let home = home_display(frame, &[original], |_| Some(7));
    let back = |screens: &[Screen]| unheld_home(home, frame, screens, |_| Some(7));
    assert_eq!(back(&[original]), Some((20, frame)));
    let other = Screen { id: 21, ..original };
    assert_eq!(back(&[other]), None);
    assert_eq!(back(&[original, other]), None);
    assert_eq!(
        back(&[Screen {
            serial: 99,
            ..original
        }]),
        None
    );
    assert_eq!(
        back(&[Screen {
            role: User,
            ..original
        }]),
        None
    );
    assert_eq!(unheld_home(home, frame, &[original], |_| None), None);
    assert_eq!(unheld_home(home, frame, &[original], |_| Some(8)), None);
    let held = home_display(frame, &[original], |_| None);
    assert_eq!(unheld_home(held, frame, &[original], |_| Some(7)), None);
    // The old spot is occupied, but the original display moved with its lifetime intact.
    let moved = Screen {
        bounds: original.bounds.offset(1280.0, 0.0),
        ..original
    };
    assert_eq!(back(&[other, moved]), Some((20, frame.offset(1280.0, 0.0))));
}

#[test]
fn an_external_display_keeps_its_window_until_unplugged() {
    let external = screen(2, rect(1500.0, 0.0, 1920.0, 1080.0), User);
    let main = screen(1, rect(0.0, 0.0, 1500.0, 980.0), User);
    let frame = rect(1700.0, 80.0, 800.0, 600.0);
    let display = home_display(frame, &[main, external], |_| None);
    let restore = Placement::Restore { frame, display };
    let moved = Screen {
        bounds: external.bounds.offset(-3420.0, 0.0),
        ..external
    };
    let replacement = Screen {
        serial: 42,
        ..external
    };
    assert_eq!(
        return_to(
            restore,
            1,
            &[main, screen(3, external.bounds, Agent), moved]
        ),
        Return::Home {
            frame: frame.offset(-3420.0, 0.0),
            screen: moved
        }
    );
    assert_eq!(returns(restore, 1, &[main, replacement]), To::Placed(1));
    assert_eq!(returns(restore, 1, &[main]), To::Placed(1));
    assert_eq!(
        home_display(frame, &[external, replacement], |_| None),
        None
    );
}
