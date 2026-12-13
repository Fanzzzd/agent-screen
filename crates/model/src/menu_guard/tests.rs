use super::*;
use crate::key_hold::{self, KeyHold, Kind, Seen};

const FINDER: i32 = 300;
const CURSOR: i32 = 200;
const OWN: i32 = 100;
const SAFARI: i32 = 400;
const PREVIEW: i32 = 500;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn menu(app: i32, since_open: Duration) -> Menu {
    Menu { app, since_open }
}

/// The guard holding Cursor's input for `menus`, with no input yet.
fn holding(menus: &[Menu]) -> Look<'_> {
    Look {
        menus,
        front: Some(CURSOR),
        own: OWN,
        hold: Hold::Holding { front: CURSOR },
        other_hold: false,
        user_input: false,
        since_close: None,
        opening: false,
        closing: Why::UserInput,
    }
}

/// Agent A's menu, still closing, shows in the list while agent B's
/// right click in Finder waits for its menu: the wait goes on until
/// Finder's menu shows. From the `CodeRabbit` review of #485.
#[test]
fn another_apps_menu_leaves_a_press_waiting() -> Result<(), &'static str> {
    let opening = Opening::new(FINDER, Some(CURSOR), OWN, 0).ok_or("guard Cursor")?;
    assert!(opening.waiting(ms(40), Some(CURSOR), &[PREVIEW]));
    assert!(!opening.waiting(ms(40), Some(CURSOR), &[PREVIEW, FINDER]));
    // The time limit and a front change still end it.
    assert!(!opening.waiting(LIST_EVERY, Some(CURSOR), &[PREVIEW]));
    assert!(!opening.waiting(ms(40), Some(SAFARI), &[PREVIEW]));
    Ok(())
}

/// VM benchmark r28: on a loaded Mac Finder listed its right-click menu
/// about 490 ms after the press, and the guard's looks came up to 76 ms
/// late. The wait stretches to cover it, and never past `OPENING_MAX`.
#[test]
fn a_slow_mac_waits_longer_for_the_menu() -> Result<(), &'static str> {
    assert_eq!(opening_wait(Duration::ZERO), LIST_EVERY);
    assert!(opening_wait(ms(76)) >= ms(490));
    assert_eq!(opening_wait(Duration::from_secs(5)), OPENING_MAX);
    let mut opening = Opening::new(FINDER, Some(CURSOR), OWN, 0).ok_or("guard Cursor")?;
    assert!(!opening.waiting(ms(300), Some(CURSOR), &[]));
    opening.note_delay(ms(76));
    opening.note_delay(ms(10));
    assert!(opening.waiting(ms(300), Some(CURSOR), &[]));
    assert!(!opening.waiting(OPENING_MAX, Some(CURSOR), &[]));
    Ok(())
}

/// A hit test that timed out can't rule out a menu button: the click
/// gets the opening hold. From the `CodeRabbit` review of #485.
#[test]
fn an_unanswered_role_read_guards_the_click() {
    assert!(guards_click(Opener::Menu));
    assert!(guards_click(Opener::Unknown));
    assert!(!guards_click(Opener::NotMenu));
}

/// One agent's menu reached the 10-minute limit while another agent's
/// opened a moment ago: only the expired one closes, and the guard keeps
/// holding for the fresh one. From the `CodeRabbit` review of #472.
#[test]
fn the_time_limit_closes_only_the_expired_menu() {
    assert!(closes(Why::Limit, GUARD_MAX));
    assert!(!closes(Why::Limit, ms(200)));
    assert!(closes(Why::UserInput, ms(200)));
    let fresh = [menu(SAFARI, ms(200))];
    let closing = Look {
        since_close: Some(ms(100)),
        closing: Why::Limit,
        ..holding(&fresh)
    };
    assert_eq!(step(closing), Step::KeepForOpening);
    let both = [menu(FINDER, GUARD_MAX), menu(SAFARI, ms(200))];
    assert_eq!(
        step(Look {
            menus: &both,
            ..closing
        }),
        Step::Keep
    );
}

/// An agent's input during the close wait may open a new menu: its app
/// stays watched after the old menu stayed open. From the `CodeRabbit` review of #472.
#[test]
fn input_during_the_close_keeps_its_app_watched() {
    assert!(!watch_after_timeout(true, ms(100), ms(200)));
    assert!(watch_after_timeout(true, ms(300), ms(200)));
    assert!(watch_after_timeout(false, ms(100), ms(200)));
}

/// Agent A's menu closes while agent B's right click may be opening
/// another, with no hold of its own. The guard keeps holding until B's
/// press shows a menu or turns out to open nothing.
#[test]
fn a_second_menu_still_opening_keeps_the_guards_hold() {
    let closed = Look {
        menus: &[],
        user_input: true,
        since_close: Some(ms(100)),
        opening: true,
        ..holding(&[])
    };
    assert_eq!(step(closed), Step::KeepForOpening);
    let closed_itself = Look {
        opening: true,
        ..holding(&[])
    };
    assert_eq!(step(closed_itself), Step::Keep);
    // Once B's press opened nothing, the hold ends as before.
    assert_eq!(
        step(Look {
            opening: false,
            ..closed
        }),
        Step::Release(End::Closed)
    );
    assert_eq!(step(holding(&[])), Step::Release(End::MenuClosed));
    assert_eq!(
        after_close(End::NotMenu, true, true, false),
        Step::KeepForOpening
    );
    // A menu that stayed open still ends the hold, dropping its keys.
    assert_eq!(
        after_close(End::CloseTimedOut, true, true, false),
        Step::Release(End::CloseTimedOut)
    );
    // Nothing held: nothing to keep.
    assert_eq!(
        after_close(End::Closed, false, true, false),
        Step::Release(End::Closed)
    );
}

#[test]
fn a_menu_in_a_background_app_is_guarded_and_one_in_the_users_app_or_ours_is_not() {
    let finder = [menu(FINDER, ms(0))];
    assert_eq!(guards(&finder, Some(CURSOR), OWN), Some(CURSOR));
    assert_eq!(guards(&finder, Some(FINDER), OWN), None);
    assert_eq!(guards(&finder, Some(OWN), OWN), None);
    assert_eq!(guards(&finder, None, OWN), None);
}

#[test]
fn a_key_between_the_right_click_and_the_first_menu_snapshot_closes_the_menu()
-> Result<(), &'static str> {
    let opening = Opening::new(FINDER, Some(CURSOR), OWN, 41).ok_or("guard Cursor")?;
    assert!(opening.waiting(ms(8), Some(CURSOR), &[]));
    // Finder is already tracking. The user's key is held before the
    // first snapshot showing the menu, so the counter is now 42.
    assert!(!opening.waiting(ms(110), Some(CURSOR), &[FINDER]));
    let menus = [menu(FINDER, ms(0))];
    let look = Look {
        hold: Hold::Holding {
            front: opening.front,
        },
        user_input: opening.input_from != 42,
        ..holding(&menus)
    };
    assert_eq!(step(look), Step::Close(Why::UserInput));
    Ok(())
}

#[test]
fn an_expected_menu_never_holds_for_itself_or_past_one_window_poll() -> Result<(), &'static str> {
    for front in [None, Some(FINDER), Some(OWN)] {
        assert!(Opening::new(FINDER, front, OWN, 0).is_none());
    }
    let opening = Opening::new(FINDER, Some(CURSOR), OWN, 0).ok_or("guard Cursor")?;
    assert!(
        opening.waiting(ms(1), None, &[]),
        "a missing front is not a switch"
    );
    assert!(!opening.waiting(ms(1), Some(SAFARI), &[]));
    assert!(!opening.waiting(LIST_EVERY, Some(CURSOR), &[]));
    assert_eq!(step(holding(&[])), Step::Release(End::MenuClosed));
    Ok(())
}

/// The benchmark's interleaving: the agent right-clicks in Finder, the
/// menu stays open, and the user, typing in Cursor, presses a key. The
/// key is held, the menu closes, and only then does the key go out, to
/// Cursor.
#[test]
fn the_users_key_while_an_agents_menu_is_open_closes_it_then_goes_to_their_app() {
    let mut l = holding(&[]);
    l.hold = Hold::None;
    let open = [menu(FINDER, ms(0))];
    l.menus = &open;
    assert_eq!(step(l), Step::Hold(CURSOR));
    let open = [menu(FINDER, ms(800))];
    assert_eq!(step(holding(&open)), Step::Keep);
    let typed = Look {
        user_input: true,
        ..holding(&open)
    };
    assert_eq!(step(typed), Step::Close(Why::UserInput));
    let closing = Look {
        since_close: Some(ms(40)),
        ..typed
    };
    assert_eq!(step(closing), Step::Keep);
    let gone = Look {
        menus: &[],
        since_close: Some(ms(100)),
        ..typed
    };
    assert_eq!(step(gone), Step::Release(End::Closed));
}

#[test]
fn a_menu_the_agent_closes_itself_ends_the_hold_with_nothing_held() {
    assert_eq!(step(holding(&[])), Step::Release(End::MenuClosed));
    let idle = Look {
        hold: Hold::None,
        ..holding(&[])
    };
    assert_eq!(step(idle), Step::Keep);
}

#[test]
fn a_menu_that_wont_close_ends_the_hold_without_replaying_keys() {
    let open = [menu(FINDER, ms(2000))];
    let l = Look {
        user_input: true,
        since_close: Some(CLOSE_WAIT),
        ..holding(&open)
    };
    assert_eq!(step(l), Step::Release(End::CloseTimedOut));
    assert_eq!(End::CloseTimedOut.hold_end(), key_hold::End::TimedOut);
    // A fresh list showing closure wins even at the exact deadline.
    assert_eq!(step(Look { menus: &[], ..l }), Step::Release(End::Closed));
    assert_eq!(End::Closed.hold_end(), key_hold::End::HandedBack);
    assert_eq!(End::NotMenu.hold_end(), key_hold::End::HandedBack);
}

#[test]
fn the_next_key_is_guarded_after_a_temporary_stall_but_retries_are_bounded() {
    let open = [menu(FINDER, ms(1000))];
    let mut dismissal = Dismissal::default();
    assert!(dismissal.pending());
    assert!(dismissal.rearm(open[0].since_open));
    let released = Look {
        hold: Hold::None,
        ..holding(&open)
    };
    assert_eq!(step(released), Step::Hold(CURSOR));
    let next_key = Look {
        user_input: true,
        ..holding(&open)
    };
    assert_eq!(step(next_key), Step::Close(Why::UserInput));
    assert!(dismissal.pending());
    dismissal.accept();
    assert!(!dismissal.pending());
    assert!(!dismissal.rearm(ms(1700)));
    assert!(!Dismissal::default().rearm(GUARD_MAX));
}

#[test]
fn checking_for_a_closed_window_never_adds_an_extra_poll_to_the_deadline() {
    assert_eq!(close_poll(ms(0), true), LOOK_EVERY / 2);
    assert_eq!(close_poll(ms(0), false), LOOK_EVERY);
    assert_eq!(close_poll(CLOSE_WAIT.saturating_sub(ms(2)), false), ms(2));
    assert_eq!(close_poll(CLOSE_WAIT + ms(5), true), Duration::ZERO);
}

/// An agent may think for minutes with its menu open; with no input of
/// the user's, the menu stays open well past the old 30 s.
#[test]
fn a_menu_left_open_while_the_agent_thinks_stays_until_the_limit() {
    let thinking = [menu(FINDER, Duration::from_secs(120))];
    assert_eq!(step(holding(&thinking)), Step::Keep);
    let gone = [menu(FINDER, GUARD_MAX)];
    assert_eq!(step(holding(&gone)), Step::Close(Why::Limit));
    let unguarded = Look {
        hold: Hold::None,
        front: Some(OWN),
        ..holding(&gone)
    };
    assert_eq!(step(unguarded), Step::Close(Why::Limit));
}

/// Finding 1: while Agent Screen's Viewer or the menu's own app is in
/// front, the guard can't hold; it keeps watching the open menu, and
/// holds once the user is back in their app, minutes later.
#[test]
fn an_unguarded_menu_is_watched_and_held_once_the_guard_may() {
    let open = [menu(FINDER, ms(200))];
    let mut l = Look {
        hold: Hold::None,
        front: Some(OWN),
        ..holding(&open)
    };
    assert_eq!(step(l), Step::Keep, "the Viewer is in front");
    l.front = Some(FINDER);
    assert_eq!(step(l), Step::Keep, "the menu's app is in front");
    l.front = None;
    assert_eq!(step(l), Step::Keep, "the front is unknown");
    assert!(
        watching(Duration::from_secs(60), true),
        "an open menu keeps its app watched long after the agent's input"
    );
    assert!(!watching(OPENS_WITHIN, false));
    let later = [menu(FINDER, Duration::from_secs(60))];
    l.menus = &later;
    l.front = Some(CURSOR);
    assert_eq!(step(l), Step::Hold(CURSOR), "the user is back in Cursor");
}

/// Finding 1, from a hold: the user goes to the menu's app, where their
/// input goes as they mean it to, and comes back. The guard holds again.
#[test]
fn the_user_visiting_the_menus_app_and_coming_back_holds_again() {
    let open = [menu(FINDER, ms(500))];
    let in_finder = Look {
        front: Some(FINDER),
        ..holding(&open)
    };
    assert_eq!(step(in_finder), Step::Release(End::UserInApp));
    let released = Look {
        hold: Hold::None,
        ..in_finder
    };
    assert_eq!(step(released), Step::Keep);
    let back = Look {
        front: Some(CURSOR),
        ..released
    };
    assert_eq!(step(back), Step::Hold(CURSOR));
}

/// Finding 2: two agents' menus, in Finder and Preview, share the one
/// hold. The second menu opening changes nothing, the user's key closes
/// both, and the hold waits until both are gone.
#[test]
fn two_menus_share_one_hold_and_the_users_key_closes_both() {
    let one = [menu(FINDER, ms(3000))];
    assert_eq!(step(holding(&one)), Step::Keep);
    let both = [menu(FINDER, ms(3200)), menu(PREVIEW, ms(0))];
    assert_eq!(step(holding(&both)), Step::Keep, "nothing closes unasked");
    let typed = Look {
        user_input: true,
        ..holding(&both)
    };
    assert_eq!(step(typed), Step::Close(Why::UserInput));
    let one_left = [menu(PREVIEW, ms(100))];
    let closing = Look {
        menus: &one_left,
        since_close: Some(ms(80)),
        ..typed
    };
    assert_eq!(step(closing), Step::Keep, "Preview's menu is still open");
    let gone = Look {
        menus: &[],
        ..closing
    };
    assert_eq!(step(gone), Step::Release(End::Closed));
    // The user in one menu's app: the other's menu doesn't hold them.
    let in_preview = Look {
        front: Some(PREVIEW),
        ..holding(&both)
    };
    assert_eq!(step(in_preview), Step::Release(End::UserInApp));
}

/// Finding 3: a front hold or a launch's hold takes over the guard's
/// hold. The menu stays open, and the guard holds again once that hold
/// ends.
#[test]
fn a_hold_taken_over_holds_again_once_the_other_ends() {
    let open = [menu(FINDER, ms(5000))];
    let taken = Look {
        hold: Hold::None,
        other_hold: true,
        ..holding(&open)
    };
    assert_eq!(step(taken), Step::Keep, "no close without the user");
    let ended = Look {
        other_hold: false,
        ..taken
    };
    assert_eq!(step(ended), Step::Hold(CURSOR));
}

/// Finding 3: the user types while the other hold has their keys. The
/// other hold took them, so the menus close before it sends them on.
#[test]
fn the_users_key_during_the_other_hold_closes_the_menu() {
    let open = [menu(FINDER, ms(5000))];
    let l = Look {
        hold: Hold::None,
        other_hold: true,
        user_input: true,
        ..holding(&open)
    };
    assert_eq!(step(l), Step::Close(Why::UserInput));
}

/// Finding 3: another agent's app takes the front for a moment, then the
/// user's app is back. The guard follows the front, holding each app's
/// input in turn, and the menu never closes without the user. A move of
/// the user's own to Safari, which looks the same, holds Safari's input.
#[test]
fn a_front_moved_away_and_back_holds_again_and_never_closes_the_menu() {
    let open = [menu(FINDER, ms(3000))];
    let moved = Look {
        front: Some(SAFARI),
        ..holding(&open)
    };
    assert_eq!(step(moved), Step::Release(End::FrontMoved));
    let released = Look {
        hold: Hold::None,
        ..moved
    };
    assert_eq!(step(released), Step::Hold(SAFARI));
    let back = Look {
        hold: Hold::Holding { front: SAFARI },
        front: Some(CURSOR),
        ..moved
    };
    assert_eq!(step(back), Step::Release(End::FrontMoved));
    let to_viewer = Look {
        front: Some(OWN),
        ..holding(&open)
    };
    assert_eq!(step(to_viewer), Step::Release(End::FrontMoved));
    let unknown = Look {
        front: None,
        ..holding(&open)
    };
    assert_eq!(step(unknown), Step::Keep, "an unknown front is no move");
}

/// The new hold takes what the guard's held first, and the release of a
/// key pressed during the guard is held with it, so nothing goes out to
/// the agent's menu in between.
#[test]
fn a_taken_over_hold_hands_its_input_to_the_new_one() {
    let seen = |kind, code| Seen {
        front: CURSOR,
        kind,
        code,
        ours: false,
    };
    let mut guard = KeyHold::new(CURSOR);
    guard.see(seen(Kind::KeyDown, 4), "a down");
    let mut front = KeyHold::new(CURSOR).also(OWN).take_over(&mut guard);
    assert_eq!(guard.ended(), Some(key_hold::End::HandedBack));
    assert!(!guard.is_open());
    assert!(front.typed());
    front.see(seen(Kind::KeyUp, 4), "a up");
    let held: Vec<_> = front
        .release(key_hold::End::HandedBack)
        .into_iter()
        .map(|(_, e)| e)
        .collect();
    assert_eq!(held, ["a down", "a up"]);
}

/// A left-click at 0 s starts a guard; a right-click at 1.3 s whose menu
/// shows at 1.6 s is still looked for, as the time runs from the last
/// input.
#[test]
fn close_together_inputs_look_from_the_last_one() {
    assert!(!looking(ms(1600)), "from the first input it is missed");
    assert!(looking(ms(300)));
    assert!(!looking(OPENS_WITHIN));
}
