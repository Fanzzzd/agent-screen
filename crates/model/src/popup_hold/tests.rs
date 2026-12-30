use super::*;
use crate::autonomy::Mode;

const DISPLAY: Rect = Rect::new(2000.0, 0.0, 1280.0, 800.0);

fn window(window: u32, pid: i32, layer: i64, bounds: Rect) -> Listed {
    Listed {
        window,
        pid,
        layer,
        alpha: 1.0,
        bounds,
    }
}

fn main() -> Listed {
    window(1, 7, 0, Rect::new(2100.0, 100.0, 800.0, 600.0))
}

fn card(id: u32) -> Listed {
    window(id, 7, 0, Rect::new(2300.0, 150.0, 240.0, 180.0))
}

#[test]
fn a_card_over_its_apps_window_is_the_pop_up_the_click_opened() {
    let got = opened(&[main()], &[card(2), main()], 7, DISPLAY);
    assert_eq!(
        got,
        Some(Transient {
            window: 2,
            bounds: card(2).bounds
        })
    );
}

#[test]
fn a_panel_the_app_reuses_counts_as_opened() {
    // Ordered out before the click, so not on screen then; the same id.
    assert!(opened(&[main()], &[card(2), main()], 7, DISPLAY).is_some());
    // Already open before the click: the click opened nothing.
    assert_eq!(
        opened(&[card(2), main()], &[card(2), main()], 7, DISPLAY),
        None
    );
}

#[test]
fn a_transparent_panel_the_app_reveals_counts_as_opened() {
    let faded = |alpha| [Listed { alpha, ..card(2) }, main()];
    let shown = faded(1.0);
    assert!(opened(&faded(0.0), &shown, 7, DISPLAY).is_some());
    assert_eq!(opened(&faded(0.0), &faded(0.0), 7, DISPLAY), None);
    // Faint before the click: already open.
    assert_eq!(opened(&faded(0.01), &shown, 7, DISPLAY), None);
}

#[test]
fn a_menu_at_the_menu_level_needs_no_window_under_it() {
    let menu = window(3, 7, MENU_LAYER, Rect::new(2900.0, 300.0, 200.0, 300.0));
    assert!(opened(&[main()], &[menu, main()], 7, DISPLAY).is_some());
}

/// An app that comes forward can bring the user's own panel of a pop-up's
/// shape along. `opened` tells the agent of it, and nothing more.
#[test]
fn only_a_menu_that_the_press_itself_opened_counts_as_its_menu() {
    let menu = window(3, 7, MENU_LAYER, Rect::new(2900.0, 300.0, 200.0, 300.0));
    let of = |before: &[Listed], after: &[Listed]| opened_menu(before, after, 7, DISPLAY);
    assert_eq!(of(&[main()], &[menu, main()]), Some(3));
    // The app reuses a menu's window: hidden before the press.
    let hidden = Listed { alpha: 0.0, ..menu };
    assert_eq!(of(&[hidden, main()], &[menu, main()]), Some(3));

    let panel = [card(2), main()];
    assert!(opened(&[main()], &panel, 7, DISPLAY).is_some());
    assert_eq!(of(&[main()], &panel), None);
    assert_eq!(of(&[main()], &[card(2), menu, main()]), Some(3));
    // Open before the press.
    assert_eq!(of(&[menu, main()], &[menu, main()]), None);
    assert_eq!(of(&[main()], &[hidden, main()]), None);
    let theirs = Listed { pid: 9, ..menu };
    assert_eq!(of(&[main()], &[theirs, main()]), None);
    let away = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
    assert_eq!(of(&[main()], &[away, main()]), None);
}

#[test]
fn another_apps_window_or_one_off_the_display_is_not_it() {
    // Another app's panel.
    let theirs = window(4, 9, 0, card(4).bounds);
    assert_eq!(opened(&[main()], &[theirs, main()], 7, DISPLAY), None);
    // The app's menu at the real pointer, on the user's screen.
    let away = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
    assert_eq!(opened(&[main()], &[away, main()], 7, DISPLAY), None);
    // Still invisible.
    let clear = Listed {
        alpha: 0.0,
        ..card(6)
    };
    assert_eq!(opened(&[main()], &[clear, main()], 7, DISPLAY), None);
}

#[test]
fn a_second_document_window_is_not_a_pop_up() {
    // About the size of the first: two documents, stacked.
    let second = window(8, 7, 0, Rect::new(2150.0, 120.0, 780.0, 590.0));
    assert_eq!(opened(&[main()], &[second, main()], 7, DISPLAY), None);
}

#[test]
fn only_a_grant_the_mode_opened_is_held_and_only_for_a_pop_up() {
    let t = Transient {
        window: 2,
        bounds: card(2).bounds,
    };
    assert_eq!(
        after_click(Some(&t), Opened::Mode(Mode::Auto), 1_000),
        After::Hold {
            until: 1_000 + POPUP_HOLD_CAP_MS
        }
    );
    assert_eq!(
        after_click(Some(&t), Opened::Mode(Mode::Yolo), 0),
        After::Hold {
            until: POPUP_HOLD_CAP_MS
        }
    );
    assert_eq!(
        after_click(None, Opened::Mode(Mode::Auto), 0),
        After::Restore
    );
    assert_eq!(after_click(Some(&t), Opened::User, 0), After::Restore);
}

#[test]
fn the_next_input_is_one_that_acts_not_a_hover_or_a_look() {
    for op in [
        ControlMethod::Click,
        ControlMethod::Key,
        ControlMethod::HoldKey,
        ControlMethod::Type,
        ControlMethod::Scroll,
        ControlMethod::Drag,
        ControlMethod::MouseUp,
        ControlMethod::ElementAction,
    ] {
        assert!(is_next_input(op), "{op:?}");
    }
    for op in [
        ControlMethod::Move,
        ControlMethod::MouseDown,
        ControlMethod::Screenshot,
        ControlMethod::WindowState,
        ControlMethod::ListWindows,
        ControlMethod::Settle,
    ] {
        assert!(!is_next_input(op), "{op:?}");
    }
}

#[test]
fn a_pop_up_that_opened_and_closed_in_the_background_gets_the_note() {
    assert_eq!(
        background_note(true, true, false, false),
        Some(BackgroundNote::ClosedAtOnce)
    );
    // It stayed open: nothing to say.
    assert_eq!(background_note(true, false, false, false), None);
    assert_eq!(background_note(true, false, false, true), None);
    // Nothing opened, in an app not known to do so.
    assert_eq!(background_note(false, false, false, false), None);
}

#[test]
fn a_known_app_in_the_background_gets_the_note_when_nothing_opened() {
    assert_eq!(
        background_note(false, false, false, true),
        Some(BackgroundNote::Known)
    );
    assert_eq!(
        background_note(true, true, false, true),
        Some(BackgroundNote::ClosedAtOnce)
    );
}

#[test]
fn a_display_hears_once_that_an_app_is_known_for_it() {
    assert!(tells(BackgroundNote::Known, true));
    assert!(!tells(BackgroundNote::Known, false));
    // What this click showed is said every time.
    for note in [BackgroundNote::ClosedAtOnce, BackgroundNote::Elsewhere] {
        assert!(tells(note, true) && tells(note, false));
    }
}

#[test]
fn an_app_in_front_gets_no_note() {
    for (open, closed, learned) in [
        (true, true, false),
        (true, true, true),
        (false, false, true),
        (true, false, true),
    ] {
        assert_eq!(background_note(open, closed, true, learned), None);
    }
}

#[test]
fn what_teaches_that_an_app_closes_its_pop_ups_in_the_background() {
    assert!(learns(true, true, false));
    assert!(!learns(true, true, true));
    assert!(!learns(true, false, false));
    assert!(!learns(false, false, false));
}

#[test]
fn an_input_that_sent_something_ends_the_hold_and_one_that_sent_nothing_keeps_it() {
    assert_eq!(after_next_input(Next::Other, Input::Sent, true), Held::Ends);
    assert_eq!(
        after_next_input(Next::Other, Input::Sent, false),
        Held::Ends
    );
    // Refused before its press, as a click whose target changed: the
    // pop-up is still what the agent acts on next.
    for next in [Next::Other, Next::Typing, Next::MovesOn] {
        assert_eq!(after_next_input(next, Input::Nothing, false), Held::Stays);
    }
}

#[test]
fn typing_into_the_field_keeps_the_hold_so_its_results_can_show() {
    // A search box whose results show only while the app is in front:
    // Select All, then the query, then a look at the results.
    for (op, keys, text) in [
        (ControlMethod::Key, Some("cmd+a"), None),
        (ControlMethod::Type, None, Some("Atticus")),
        (ControlMethod::Key, Some("down down"), None),
        (ControlMethod::Key, Some("backspace"), None),
        (ControlMethod::HoldKey, Some("shift"), None),
    ] {
        let next = Next::of(Some(op), keys, text);
        assert_eq!(next, Next::Typing, "{op:?} {keys:?} {text:?}");
        // Whether the app's pop-up is still open does not matter: its
        // results may come later.
        assert_eq!(after_next_input(next, Input::Sent, false), Held::Stays);
        assert_eq!(after_next_input(next, Input::Sent, true), Held::Stays);
    }
}

#[test]
fn return_escape_and_tab_end_the_hold_unless_a_pop_up_is_still_open() {
    for (op, keys, text) in [
        (ControlMethod::Key, Some("Return"), None),
        (ControlMethod::Key, Some("enter"), None),
        (ControlMethod::Key, Some("kp_enter"), None),
        (ControlMethod::Key, Some("Escape"), None),
        (ControlMethod::Key, Some("shift+tab"), None),
        (ControlMethod::Key, Some("cmd+a Return"), None),
        (ControlMethod::Type, None, Some("Atticus\n")),
        (ControlMethod::Type, None, Some("a\tb")),
    ] {
        let next = Next::of(Some(op), keys, text);
        assert_eq!(next, Next::MovesOn, "{op:?} {keys:?} {text:?}");
        // It chose a result, or closed the results: the user's front
        // app comes back.
        assert_eq!(after_next_input(next, Input::Sent, false), Held::Ends);
        // The results are still open, as after Tab: the agent chooses
        // in them next.
        assert_eq!(after_next_input(next, Input::Sent, true), Held::Stays);
    }
}

#[test]
fn clicks_scrolls_drags_and_element_actions_are_not_typing() {
    for op in [
        ControlMethod::Click,
        ControlMethod::MouseUp,
        ControlMethod::Drag,
        ControlMethod::Scroll,
        ControlMethod::ElementAction,
    ] {
        assert_eq!(Next::of(Some(op), None, None), Next::Other, "{op:?}");
    }
    assert_eq!(Next::of(None, Some("a"), Some("a")), Next::Other);
    // Keys that do not parse are refused before they send anything.
    assert_eq!(
        Next::of(Some(ControlMethod::Key), Some("cmd+nosuchkey"), None),
        Next::Other
    );
    assert_eq!(Next::of(Some(ControlMethod::Type), None, None), Next::Other);
}

#[test]
fn typing_renews_the_cap_up_to_an_absolute_bound() {
    assert_eq!(
        renewed(1_000, 5_000),
        (5_000 + POPUP_HOLD_CAP_MS).min(1_000 + POPUP_HOLD_MAX_MS)
    );
    // Never later than the bound after the click, however long the
    // session types.
    assert_eq!(renewed(1_000, 50_000), 1_000 + POPUP_HOLD_MAX_MS);
    assert_eq!(renewed(1_000, 90_000), 1_000 + POPUP_HOLD_MAX_MS);
}

#[test]
fn a_hold_follows_the_results_window_only_after_typing() {
    // The app drew the results for the new text in a new window.
    assert_eq!(follows(77, true, Some(78)), Some(78));
    // Nothing typed: the pop-up closed, and with it the hold.
    assert_eq!(follows(77, false, Some(78)), None);
    assert_eq!(follows(77, true, None), None);
    assert_eq!(follows(77, true, Some(77)), None);
}

#[test]
fn a_hold_teaches_only_when_a_confirmed_restore_changed_the_front_app() {
    // Open, in front, until the user's app 9 was put back and is in
    // front; gone after.
    let taught = HoldEnd {
        acted: false,
        open_before: true,
        front_before: true,
        restored_to: Some(9),
        front_after: Some(9),
        open_after: false,
    };
    assert!(learned_from_hold(7, taught));
    // Already closed before the front went back, or still open after.
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            open_before: false,
            ..taught
        }
    ));
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            open_after: true,
            ..taught
        }
    ));
    // The grant's end only checked the user's front app, the restore
    // failed or was not confirmed, or the app to put back is unknown.
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            restored_to: None,
            ..taught
        }
    ));
    // macOS names no front app after: unknown is no change.
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            front_after: None,
            ..taught
        }
    ));
    // Another app than the one put back is in front after.
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            front_after: Some(11),
            ..taught
        }
    ));
    // The pop-up's own app was the one put back, or came back.
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            restored_to: Some(7),
            front_after: Some(7),
            ..taught
        }
    ));
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            front_after: Some(7),
            ..taught
        }
    ));
    // The app was no longer in front as the hold ended.
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            front_before: false,
            ..taught
        }
    ));
    // The agent's next input ran: a choice in the pop-up closes it.
    assert!(!learned_from_hold(
        7,
        HoldEnd {
            acted: true,
            ..taught
        }
    ));
    assert!(!learned_from_hold(7, HoldEnd::default()));
}

const BACK: fn() -> bool = || false;
const FRONT: fn() -> bool = || true;

#[test]
fn a_watch_sees_a_pop_up_appear_and_go() {
    let mut watch = Watch::default();
    let before = [main()];
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    assert!(!watch.seen_open && !watch.seen_closed);
    watch.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
    assert!(watch.seen_open && !watch.seen_closed && !watch.settled());
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    assert!(watch.seen_closed && watch.settled());
    assert_eq!(watch.note(false), Some(BackgroundNote::ClosedAtOnce));
    assert!(watch.teaches());
}

#[test]
fn a_watch_sees_a_panel_revealed_and_made_transparent_again() {
    let mut watch = Watch::default();
    let shown = [card(2), main()];
    let before = [
        Listed {
            alpha: 0.0,
            ..card(2)
        },
        main(),
    ];
    watch.look(&before, &before, 7, DISPLAY, BACK);
    assert!(!watch.seen_open);
    watch.look(&before, &shown, 7, DISPLAY, BACK);
    assert!(watch.seen_open && !watch.seen_closed);
    watch.look(&before, &before, 7, DISPLAY, BACK);
    assert_eq!(watch.note(false), Some(BackgroundNote::ClosedAtOnce));
}

#[test]
fn the_front_app_is_read_with_the_look_that_saw_the_pop_up_gone() {
    let before = [main()];
    // In front as its pop-up closed: it closed for another reason,
    // whatever is in front when the reply comes.
    let mut watch = Watch::default();
    watch.look(&before, &[card(2), main()], 7, DISPLAY, || {
        panic!("asked before the pop-up was gone")
    });
    watch.look(&before, &[main()], 7, DISPLAY, FRONT);
    assert_eq!(watch.note(false), None);
    assert_eq!(watch.note(true), None);
    assert!(!watch.teaches());
    // Asked once: a later look does not read it again.
    watch.look(&before, &[main()], 7, DISPLAY, || {
        panic!("asked a second time")
    });
    // In the background then, and brought forward only after: told.
    let mut watch = Watch::default();
    watch.look(&before, &[card(2), main()], 7, DISPLAY, FRONT);
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    watch.end(true);
    assert_eq!(watch.note(false), Some(BackgroundNote::ClosedAtOnce));
    assert!(watch.teaches());
}

#[test]
fn a_watch_looks_often_for_a_pop_up_to_open_and_less_often_for_it_to_close() {
    let before = [main()];
    let mut watch = Watch::default();
    // Nothing yet: a pop-up may come and go between two looks.
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    assert_eq!(watch.look_in_ms(), WATCH_LOOK_MS);
    // Open: its close stays to be seen.
    watch.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
    assert_eq!(watch.look_in_ms(), WATCH_OPEN_LOOK_MS);
    const { assert!(WATCH_OPEN_LOOK_MS > WATCH_LOOK_MS) };
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    assert!(watch.finished());
}

#[test]
fn a_watch_has_no_note_until_it_is_finished() {
    let mut watch = Watch::default();
    let before = [main()];
    // Nothing yet, 200 ms after the click, in an app known for it: the
    // pop-up may still open, so the watch stays and says nothing.
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    assert!(!watch.finished());
    assert_eq!(watch.note(true), None);
    // It opens late, and shows in the click's own screenshot: still
    // watched, still nothing to say.
    watch.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
    assert!(!watch.finished());
    assert_eq!(watch.note(true), None);
    // It closes after that reply: the next reply tells.
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    assert!(watch.finished());
    assert_eq!(watch.note(true), Some(BackgroundNote::ClosedAtOnce));
    // Nothing ever opened: finished when its time is up, and only
    // then known for it.
    let mut quiet = Watch::default();
    quiet.look(&before, &[main()], 7, DISPLAY, BACK);
    assert!(!quiet.finished());
    assert_eq!(quiet.note(true), None);
    quiet.end(false);
    assert!(quiet.finished());
    assert_eq!(quiet.note(true), Some(BackgroundNote::Known));
    assert_eq!(quiet.note(false), None);
    // In front as its time was up: an app in front shows its pop-ups.
    let mut front = Watch::default();
    front.end(true);
    assert_eq!(front.note(true), None);
    // A pop-up off the display settles it at once.
    let mut away = Watch::default();
    let menu = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
    away.look(&before, &[menu, main()], 7, DISPLAY, BACK);
    assert!(away.finished());
}

#[test]
fn a_watch_the_next_input_cut_short_does_not_say_nothing_opened() {
    let before = [main()];
    let mut watch = Watch::default();
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    watch.cut();
    // Finished, so a reply takes it away, with no note: its time was
    // not up, and the pop-up might have opened yet.
    assert!(watch.finished());
    assert_eq!(watch.note(true), None);
    // It looks no more: the input may close a pop-up itself.
    watch.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    assert!(!watch.seen_open && !watch.seen_closed);
    watch.end(false);
    assert_eq!(watch.note(true), None);
    // What it saw before the input stays.
    let mut seen = Watch::default();
    seen.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
    seen.look(&before, &[main()], 7, DISPLAY, BACK);
    seen.cut();
    assert_eq!(seen.note(false), Some(BackgroundNote::ClosedAtOnce));
    // An ended watch stays ended.
    let mut ended = Watch::default();
    ended.end(false);
    ended.cut();
    assert_eq!(ended.note(true), Some(BackgroundNote::Known));
}

#[test]
fn a_watch_ignores_what_was_open_before_and_other_apps() {
    let mut watch = Watch::default();
    let before = [card(2), main()];
    // The card open before the click closes: the click closed it.
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    // Another app's panel comes and goes.
    watch.look(
        &before,
        &[window(4, 9, 0, card(4).bounds), main()],
        7,
        DISPLAY,
        BACK,
    );
    watch.look(&before, &[main()], 7, DISPLAY, BACK);
    assert_eq!(watch, Watch::default());
    assert_eq!(watch.note(false), None);
}

#[test]
fn a_watch_reports_a_menu_that_opened_off_the_display() {
    let mut watch = Watch::default();
    let away = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
    watch.look(&[main()], &[away, main()], 7, DISPLAY, BACK);
    assert!(watch.elsewhere && !watch.seen_open);
    assert_eq!(watch.note(false), Some(BackgroundNote::Elsewhere));
    // In front too: the pointer is the user's either way.
    let mut watch = Watch::default();
    watch.look(&[main()], &[away, main()], 7, DISPLAY, FRONT);
    watch.end(true);
    assert_eq!(watch.note(false), Some(BackgroundNote::Elsewhere));
    // A new document window elsewhere is not a pop-up.
    let mut watch = Watch::default();
    let document = window(6, 7, 0, Rect::new(100.0, 100.0, 600.0, 400.0));
    watch.look(&[main()], &[document, main()], 7, DISPLAY, BACK);
    assert!(!watch.elsewhere);
}
