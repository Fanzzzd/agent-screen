use super::*;

fn chord(text: &str) -> KeyChord {
    KeyChord::parse(text).unwrap()
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "call sites pass the Option the API takes"
)]
fn users(window: u32) -> Option<Focused> {
    Some(Focused {
        window,
        on_target_display: false,
        user_window: true,
    })
}

#[test]
fn front_state_comes_from_the_front_app_and_its_focused_window() {
    assert_eq!(Front::of(false, users(9), 7), Front::No);
    assert_eq!(Front::of(false, None, 7), Front::No);
    assert_eq!(Front::of(true, users(7), 7), Front::TargetFocused);
    assert_eq!(Front::of(true, users(9), 7), Front::OtherFocused);
    assert_eq!(Front::of(true, None, 7), Front::FocusUnknown);
    assert!(Front::No.posts() && Front::TargetFocused.posts());
    assert!(!Front::OtherFocused.posts() && !Front::FocusUnknown.posts());
}

#[test]
fn a_focused_window_on_the_agents_display_is_not_the_users() {
    // #162: WeCom's only window, handed over, is focused, and the
    // agent's click lands on another of its windows there.
    let handover = Some(Focused {
        window: 9,
        on_target_display: true,
        user_window: false,
    });
    let front = Front::of(true, handover, 7);
    assert_eq!(front, Front::TargetFocused);
    assert!(front.posts() && !front.shared(true));
    assert_eq!(text_route(front, "hi\n"), TextRoute::Post);
    assert_eq!(key_route(front, chord("Right")), KeyRoute::Post);
    assert_eq!(click_route(front, true, true, 2, false), ClickRoute::Post);
    // #110: the user's window focused on their screen still refuses.
    let theirs = Front::of(true, users(9), 7);
    assert_eq!(theirs, Front::OtherFocused);
    assert_eq!(
        click_route(theirs, true, true, 2, false),
        ClickRoute::Refuse
    );
    assert_eq!(key_route(theirs, chord("Right")), KeyRoute::Refuse);
    // Not the front app: nothing changes.
    assert_eq!(Front::of(false, handover, 7), Front::No);
    // A Handover or sheet focused on the target Agent Display while the app
    // also has a window on the user's screen: not the user's window (#696),
    // so discrete keys and clicks post cleanly, while multi-character `type`
    // streams still avoid posting (#162).
    let beside_theirs = Some(Focused {
        window: 9,
        on_target_display: true,
        user_window: true,
    });
    let on_agent = Front::of(true, beside_theirs, 7);
    assert_eq!(on_agent, Front::AgentDisplayFocused);
    assert!(!on_agent.posts());
    assert!(!on_agent.shared(true));
    assert_eq!(text_route(on_agent, "hi"), TextRoute::Insert);
    assert_eq!(key_route(on_agent, chord("Return")), KeyRoute::Post);
    assert_eq!(
        click_route(on_agent, true, true, 1, false),
        ClickRoute::Post
    );
}

#[test]
fn text_is_posted_unless_the_users_window_has_focus() {
    assert_eq!(text_route(Front::No, "hi"), TextRoute::Post);
    assert_eq!(text_route(Front::TargetFocused, "hi\n"), TextRoute::Post);
    assert_eq!(text_route(Front::OtherFocused, "hi"), TextRoute::Insert);
    assert_eq!(text_route(Front::FocusUnknown, "hi"), TextRoute::Refuse);
}

#[test]
fn return_and_tab_in_text_are_keys_no_field_takes() {
    for text in ["hi\n", "a\tb", "x\r"] {
        assert_eq!(
            text_route(Front::OtherFocused, text),
            TextRoute::RefuseKeysInText
        );
    }
}

#[test]
fn only_keys_with_an_accessibility_action_go_in_beside_the_users_window() {
    let f = Front::OtherFocused;
    assert_eq!(key_route(f, chord("Return")), KeyRoute::Confirm);
    assert_eq!(key_route(f, chord("KP_Enter")), KeyRoute::Confirm);
    assert_eq!(key_route(f, chord("Escape")), KeyRoute::Cancel);
    assert_eq!(key_route(f, chord("BackSpace")), KeyRoute::DeleteBackward);
    assert_eq!(key_route(f, chord("cmd+a")), KeyRoute::SelectAll);
    assert_eq!(key_route(f, chord("Tab")), KeyRoute::FocusNext);
    assert_eq!(key_route(f, chord("shift+Tab")), KeyRoute::FocusPrevious);
    for refused in [
        "ctrl+Tab",
        "cmd+shift+Tab",
        "alt+Tab",
        "shift+Return",
        "cmd+Return",
        "a",
        "cmd+v",
        "ctrl+a",
        "Down",
    ] {
        assert_eq!(key_route(f, chord(refused)), KeyRoute::Refuse, "{refused}");
    }
}

#[test]
fn keys_are_posted_where_they_reach_only_the_agents_window() {
    for front in [Front::No, Front::TargetFocused] {
        assert_eq!(key_route(front, chord("Tab")), KeyRoute::Post);
        assert_eq!(key_route(front, chord("Return")), KeyRoute::Post);
    }
    assert_eq!(
        key_route(Front::FocusUnknown, chord("Return")),
        KeyRoute::Refuse
    );
}

#[test]
fn sheet_focused_on_target_agent_display_with_user_window_present_is_not_users_window() {
    let sheet_on_agent_display = Some(Focused {
        window: 49301,
        on_target_display: true,
        user_window: true,
    });
    let front = Front::of(true, sheet_on_agent_display, 34803);
    assert_ne!(front, Front::OtherFocused);
    assert!(!front.shared(true));
    assert_eq!(key_route(front, chord("Return")), KeyRoute::Post);
    assert_eq!(click_route(front, true, true, 1, false), ClickRoute::Post);
    // #162 safety for multi-character type streams is preserved.
    assert!(!front.posts());
    assert_eq!(text_route(front, "hello"), TextRoute::Insert);
    assert_eq!(text_route(front, "hello\n"), TextRoute::RefuseKeysInText);
}

#[test]
fn user_window_focused_off_agent_display_still_blocks() {
    let front = Front::of(true, users(99), 34803);
    assert_eq!(front, Front::OtherFocused);
    assert!(front.shared(true));
    assert!(!front.posts());
    assert_eq!(key_route(front, chord("Return")), KeyRoute::Confirm);
    assert_eq!(key_route(front, chord("Down")), KeyRoute::Refuse);
    assert_eq!(
        click_route(front, true, true, 1, false),
        ClickRoute::Accessibility
    );
    assert_eq!(click_route(front, true, true, 2, false), ClickRoute::Refuse);
    assert_eq!(text_route(front, "hello"), TextRoute::Insert);
}

#[test]
fn focus_unknown_with_user_window_still_blocks() {
    let front = Front::of(true, None, 34803);
    assert_eq!(front, Front::FocusUnknown);
    assert!(front.shared(true));
    assert!(!front.posts());
    assert_eq!(key_route(front, chord("Return")), KeyRoute::Refuse);
    assert_eq!(
        click_route(front, true, true, 1, false),
        ClickRoute::Accessibility
    );
    assert_eq!(text_route(front, "hello"), TextRoute::Refuse);
}

#[test]
fn remote_hosted_panel_classifies_by_host_app_and_keeps_stream_protection() {
    let host_panel = Some(Focused {
        window: 49295,
        on_target_display: true,
        user_window: true,
    });
    let only_on_agent = Some(Focused {
        window: 49295,
        on_target_display: true,
        user_window: false,
    });
    assert_eq!(Front::of_remote(false, host_panel), Front::No);
    assert_eq!(Front::of_remote(true, only_on_agent), Front::TargetFocused);
    // Even when the panel proxy itself is focused, a host app that also has a
    // user window classifies as AgentDisplayFocused so multi-char streams use
    // Accessibility while discrete keys post cleanly (#696).
    let front = Front::of_remote(true, host_panel);
    assert_eq!(front, Front::AgentDisplayFocused);
    assert!(!front.posts());
    assert_eq!(key_route(front, chord("Return")), KeyRoute::Post);
    assert_eq!(text_route(front, "hello"), TextRoute::Insert);
    // Host focused on the user's window or unknown focus blocks posting.
    assert_eq!(Front::of_remote(true, users(99)), Front::OtherFocused);
    assert_eq!(Front::of_remote(true, None), Front::FocusUnknown);
}

#[test]
fn only_a_plain_left_click_has_an_accessibility_route() {
    let f = Front::OtherFocused;
    assert_eq!(
        click_route(Front::No, true, false, 2, true),
        ClickRoute::Post
    );
    assert_eq!(
        click_route(Front::TargetFocused, true, true, 1, false),
        ClickRoute::Post
    );
    for user_window in [true, false] {
        assert_eq!(
            click_route(f, user_window, true, 1, false),
            ClickRoute::Accessibility
        );
        assert_eq!(
            click_route(f, user_window, false, 1, false),
            ClickRoute::Refuse
        );
        assert_eq!(
            click_route(f, user_window, true, 2, false),
            ClickRoute::Refuse
        );
        assert_eq!(
            click_route(f, user_window, true, 1, true),
            ClickRoute::Refuse
        );
    }
}

#[test]
fn with_focus_unknown_a_click_is_posted_only_when_the_user_has_no_window_of_the_app() {
    let u = Front::FocusUnknown;
    // A window of the app on the user's screens may have focus: a
    // posted click could take it.
    assert!(u.shared(true));
    assert_eq!(
        click_route(u, true, true, 1, false),
        ClickRoute::Accessibility
    );
    assert_eq!(click_route(u, true, true, 2, false), ClickRoute::Refuse);
    // All its windows on Agent Displays, as a Java app or a game that
    // never says which window has focus: clicks go out as before.
    assert!(!u.shared(false));
    assert_eq!(click_route(u, false, true, 1, false), ClickRoute::Post);
    assert_eq!(click_route(u, false, false, 2, true), ClickRoute::Post);
    assert!(Front::OtherFocused.shared(false));
    assert!(!Front::No.shared(true) && !Front::TargetFocused.shared(true));
}

#[test]
fn a_field_takes_text_and_a_control_takes_a_press() {
    let press = vec!["AXPress".to_string()];
    assert_eq!(element_use("AXTextField", &press, false), ElementUse::Text);
    assert_eq!(element_use("AXTextArea", &[], false), ElementUse::Text);
    assert_eq!(element_use("AXButton", &press, false), ElementUse::Press);
    assert_eq!(element_use("AXLink", &press, false), ElementUse::Press);
    assert_eq!(element_use("AXGroup", &[], false), ElementUse::Nothing);
    assert!(press_anyway("AXButton") && press_anyway("AXLink"));
    assert!(!press_anyway("AXGroup") && !press_anyway("AXStaticText"));
    assert!(
        MENU_ROLES.iter().all(|r| !press_anyway(r)),
        "a press role never opens a menu"
    );
    assert_eq!(element_use("AXPopUpButton", &press, true), ElementUse::Menu);
    assert_eq!(
        element_use("AXPopUpButton", &press, false),
        ElementUse::Press
    );
    assert!(takes_text("AXTextField", true, true));
    assert!(!takes_text("AXTextField", false, true), "a password field");
    assert!(!takes_text("AXTextField", true, false));
    assert!(!takes_text("AXButton", true, true));
}

#[test]
fn a_select_or_native_pop_up_opens_a_menu_and_a_page_drawn_one_does_not() {
    // A web page's select holds its menu.
    assert!(opens_menu("AXPopUpButton", Some(true), true));
    // A page's button with aria-haspopup: the page draws its menu.
    assert!(!opens_menu("AXPopUpButton", Some(true), false));
    // AppKit's pop-up buttons, and any where the page can't be told.
    assert!(opens_menu("AXPopUpButton", Some(false), false));
    assert!(opens_menu("AXPopUpButton", None, false));
    assert!(opens_menu("AXMenuButton", Some(false), false));
    assert!(!opens_menu("AXButton", Some(false), true));
    assert!(!opens_menu("AXLink", None, true));
}

#[test]
fn a_press_did_something_when_the_display_the_page_or_the_apps_windows_changed() {
    let watch = |display_changes, windows, page| Watch {
        display_changes,
        windows,
        quick: Some(1),
        focus: Some(3),
        page,
    };
    let same = watch(Some(4), Some(2), Some(7));
    assert_eq!(effect(same, same), Effect::NoneSeen);
    assert_eq!(effect(same, watch(Some(5), Some(2), Some(7))), Effect::Seen);
    assert_eq!(
        effect(same, watch(Some(4), Some(3), Some(7))),
        Effect::Seen,
        "a window opened off the display"
    );
    assert_eq!(
        effect(same, watch(Some(4), Some(2), Some(8))),
        Effect::Seen,
        "a counter's digit, too small for the display's count"
    );
    assert_eq!(
        effect(watch(None, None, Some(7)), watch(None, None, Some(7))),
        Effect::NoneSeen
    );
    // Without the page on both sides, an unchanged display says
    // nothing.
    assert_eq!(
        effect(watch(Some(4), Some(2), None), watch(Some(4), Some(2), None)),
        Effect::Unknown
    );
    assert_eq!(effect(same, watch(Some(4), Some(2), None)), Effect::Unknown);
    assert_eq!(
        effect(watch(None, Some(2), None), watch(None, Some(3), None)),
        Effect::Seen
    );
    let moved = Watch {
        quick: Some(2),
        ..same
    };
    assert_eq!(effect(same, moved), Effect::Seen, "the address moved");
    let refocused = Watch {
        focus: Some(4),
        ..same
    };
    assert_eq!(
        effect(same, refocused),
        Effect::Seen,
        "focus moved in the agent's window"
    );
    // A focus read that timed out, or focus in the user's window,
    // says nothing.
    let unread = Watch {
        focus: None,
        ..same
    };
    assert_eq!(effect(same, unread), Effect::NoneSeen);
    assert_eq!(effect(unread, same), Effect::NoneSeen);
}

#[test]
fn tab_stops_at_enabled_elements_that_take_focus_inside_the_page() {
    assert!(tab_stop("AXTextField", true, true));
    assert!(tab_stop("AXButton", true, true));
    assert!(tab_stop("AXLink", true, true));
    assert!(
        tab_stop("AXGroup", true, true),
        "an element with tabindex=0"
    );
    assert!(!tab_stop("AXButton", true, false), "a disabled button");
    assert!(!tab_stop("AXStaticText", false, true));
    assert!(!tab_stop("AXGroup", false, true), "a form");
    assert!(!tab_stop("AXWebArea", true, true));
    assert!(!tab_stop("AXScrollArea", true, true));
}

#[test]
fn tab_goes_to_the_next_stop_and_shift_tab_to_the_previous() {
    assert_eq!(next_stop(3, Some(0), true), Some(1));
    assert_eq!(next_stop(3, Some(1), false), Some(0));
    // From no stop: the first or the last, as from the page's start.
    assert_eq!(next_stop(3, None, true), Some(0));
    assert_eq!(next_stop(3, None, false), Some(2));
    // Past either end a browser moves into its own controls.
    assert_eq!(next_stop(3, Some(2), true), None);
    assert_eq!(next_stop(3, Some(0), false), None);
    assert_eq!(next_stop(0, None, true), None);
    assert_eq!(next_stop(0, None, false), None);
    assert_eq!(next_stop(2, Some(5), false), None, "a stale index");
}

#[test]
fn a_form_is_a_group_chromium_calls_one() {
    assert!(is_form("AXGroup", "", "form"));
    assert!(is_form("AXGroup", "AXLandmarkForm", "form"));
    assert!(is_form("AXGroup", "AXLandmarkForm", "formulaire"));
    assert!(!is_form("AXGroup", "", "group"));
    assert!(!is_form("AXGroup", "AXLandmarkSearch", "search"));
    assert!(!is_form("AXTextField", "", "form"));
}

#[test]
fn text_replaces_the_selection_or_goes_at_the_end() {
    assert_eq!(insert("", None, "hello"), ("hello".into(), 5));
    assert_eq!(insert("ab", None, "c"), ("abc".into(), 3));
    assert_eq!(insert("abcd", Some((1, 2)), "X"), ("aXd".into(), 2));
    assert_eq!(insert("abcd", Some((0, 0)), "X"), ("Xabcd".into(), 1));
    // Out of range, as a stale selection after the page changed it.
    assert_eq!(insert("ab", Some((9, 4)), "c"), ("abc".into(), 3));
    // UTF-16 units, as accessibility counts.
    assert_eq!(insert("😀b", Some((2, 1)), "你"), ("😀你".into(), 3));
}

#[test]
fn backspace_deletes_the_selection_or_the_character_before_the_caret() {
    assert_eq!(delete_backward("abc", None), ("ab".into(), 2));
    assert_eq!(delete_backward("abc", Some((1, 0))), ("bc".into(), 0));
    assert_eq!(delete_backward("abc", Some((0, 2))), ("c".into(), 0));
    assert_eq!(delete_backward("abc", Some((0, 0))), ("abc".into(), 0));
    assert_eq!(delete_backward("a😀", None), ("a".into(), 1));
}

#[test]
fn a_press_goes_in_only_on_an_element_that_lists_it() {
    assert!(press_goes_in(true));
    assert!(!press_goes_in(false));
}

const FRONTS: [Front; 5] = [
    Front::No,
    Front::TargetFocused,
    Front::AgentDisplayFocused,
    Front::OtherFocused,
    Front::FocusUnknown,
];

const CENTERS: [Center; 4] = [
    Center::OffDisplay,
    Center::NoWindow,
    Center::Covered,
    Center::Window,
];

#[test]
fn a_listed_press_goes_through_accessibility() {
    for front in FRONTS {
        for user_window in [false, true] {
            for center in CENTERS {
                assert_eq!(
                    element_press(true, front, user_window, center),
                    ElementPress::Ax,
                    "{front:?} {user_window} {center:?}"
                );
            }
        }
    }
}

#[test]
fn an_unlisted_press_is_a_posted_click_when_the_app_takes_input() {
    for (front, user_window) in [
        (Front::No, true),
        (Front::No, false),
        (Front::TargetFocused, true),
        (Front::AgentDisplayFocused, true),
        (Front::AgentDisplayFocused, false),
        (Front::FocusUnknown, false),
    ] {
        assert_eq!(
            element_press(false, front, user_window, Center::Window),
            ElementPress::PostedClick,
            "{front:?} {user_window}"
        );
    }
}

#[test]
fn an_unlisted_press_waits_beside_the_users_window() {
    for (front, user_window) in [
        (Front::OtherFocused, true),
        (Front::OtherFocused, false),
        (Front::FocusUnknown, true),
    ] {
        assert_eq!(
            element_press(false, front, user_window, Center::Window),
            ElementPress::WaitForFront,
            "{front:?} {user_window}"
        );
    }
}

#[test]
fn an_unlisted_press_whose_click_cant_reach_its_window_is_refused() {
    for front in FRONTS {
        for user_window in [false, true] {
            for center in [Center::OffDisplay, Center::NoWindow, Center::Covered] {
                assert_eq!(
                    element_press(false, front, user_window, center),
                    ElementPress::Refuse(center)
                );
            }
        }
    }
}

#[test]
fn the_center_belongs_to_the_requested_window_only() {
    assert_eq!(Center::of(false, Some(7), &[7]), Center::OffDisplay);
    assert_eq!(Center::of(true, None, &[7]), Center::NoWindow);
    assert_eq!(Center::of(true, Some(8), &[7]), Center::Covered);
    assert_eq!(Center::of(true, Some(7), &[7]), Center::Window);
    // A sheet of the requested window is the element's own.
    assert_eq!(Center::of(true, Some(9), &[7, 9]), Center::Window);
}

#[test]
fn a_bound_click_reaches_only_a_window_the_element_owns_or_hosts() {
    // The element's window 7 and its sheet 9.
    let own = [7, 9];
    // Its window, its sheet, and a panel another process draws in
    // window 7, found by its host.
    assert!(bound_click_reaches(Some(7), &own));
    assert!(bound_click_reaches(Some(9), &own));
    // Another window of the app over it, a menu, or nothing.
    assert!(!bound_click_reaches(Some(12), &own));
    assert!(!bound_click_reaches(None, &own));
    assert!(!bound_click_reaches(Some(7), &[]));
}

#[test]
fn a_press_goes_out_only_if_the_point_still_shows_its_window() {
    let own = [7, 9];
    // Aimed at window 7 itself, and at panel 30 window 7 hosts.
    assert!(press_still_bound((7, 7), Some((7, 7)), &own));
    assert!(press_still_bound((30, 7), Some((30, 7)), &own));
    // During the wait, another window came over the point, a panel
    // opened over it, the window moved away, or it was never own.
    assert!(!press_still_bound((7, 7), Some((12, 12)), &own));
    assert!(!press_still_bound((7, 7), Some((30, 7)), &own));
    assert!(!press_still_bound((7, 7), None, &own));
    assert!(!press_still_bound((12, 12), Some((12, 12)), &own));
}

#[test]
fn a_click_cut_after_its_first_press_is_final_and_never_waits_again() {
    assert_eq!(click_end(true, false, false), ClickEnd::Sent);
    // Held back before anything went out: the whole click waits.
    assert_eq!(click_end(false, true, false), ClickEnd::Wait);
    assert_eq!(click_end(false, false, true), ClickEnd::Nothing);
    assert_eq!(click_end(false, false, false), ClickEnd::Nothing);
    // A double click whose second press was held back: one press went
    // in, and a wait would send two more.
    assert_eq!(click_end(true, true, false), ClickEnd::Partial);
    assert_eq!(click_end(true, false, true), ClickEnd::Partial);
}

#[test]
fn a_press_click_goes_out_by_the_window_that_hosts_the_hit() {
    // At mouse-down the hit's host window is checked: a panel another
    // process draws in the element's window counts as that window, so
    // its click is the element's; another window of the same app
    // covering the point, or none, gets nothing.
    let own = [7];
    assert_eq!(Center::of(true, Some(7), &own), Center::Window);
    assert_eq!(Center::of(true, Some(12), &own), Center::Covered);
    assert_eq!(Center::of(true, None, &own), Center::NoWindow);
}

#[test]
fn the_users_window_is_remembered_before_the_agents_input_never_the_agents() {
    // The user's window has focus as the replay starts.
    assert_eq!(user_window_to_remember(Some(7), false), Some(7));
    // Read after a wake, the agent's window would be focused: never
    // remembered as the user's.
    assert_eq!(user_window_to_remember(Some(9), true), None);
    assert_eq!(user_window_to_remember(None, false), None);
}

#[test]
fn focus_goes_back_only_from_the_agents_window() {
    assert_eq!(hand_back(7, Some(9), true, false), HandBack::Restore);
    assert_eq!(hand_back(7, Some(7), false, false), HandBack::Keep);
    assert_eq!(hand_back(7, None, false, false), HandBack::Retry);
    assert_eq!(hand_back(7, Some(8), false, false), HandBack::Leave);
}

#[test]
fn a_chromium_app_naming_the_users_window_while_the_agents_is_main_gets_it_back() {
    assert_eq!(hand_back(7, Some(7), false, true), HandBack::Restore);
    // A window the user picked since stays theirs.
    assert_eq!(hand_back(7, Some(8), false, true), HandBack::Leave);
    assert_eq!(hand_back(7, None, false, true), HandBack::Retry);
}

#[test]
fn no_focus_record_while_another_window_of_the_app_is_key() {
    // The user's window 7 is key in the background app: waking the
    // agent's window 9, or handing focus back to 7 while 9 is key.
    assert!(!focus_record_needed(Some(7), true));
}

#[test]
fn no_focus_record_to_a_window_that_is_key_already() {
    // The agent's window 9 was key before the front app changed.
    assert!(!focus_record_needed(Some(9), true));
}

#[test]
fn a_focus_record_still_goes_when_no_key_window_is_known() {
    // The app said it has none, as for a new window.
    assert!(focus_record_needed(None, true));
}

#[test]
fn no_focus_record_when_the_key_window_read_failed() {
    // Finder under load let the read time out: a record would make it the
    // active app over the user's front window.
    assert!(!focus_record_needed(None, false));
}

#[test]
fn a_failed_hand_back_is_kept_and_tried_again_a_few_times() {
    // The AXMain write timed out: keep the user's window, retry soon.
    assert_eq!(after_hand_back(HandBack::Restore, false, 0), Some(1));
    assert_eq!(after_hand_back(HandBack::Restore, false, 1), Some(2));
    // Then let it go, as for an app that stopped answering.
    assert_eq!(after_hand_back(HandBack::Restore, false, 2), None);
    // A pass the app didn't answer counts once a write failed.
    assert_eq!(after_hand_back(HandBack::Retry, false, 1), Some(2));
    assert_eq!(after_hand_back(HandBack::Retry, false, 2), None);
}

#[test]
fn a_retry_ends_when_focus_went_back_or_the_user_picked_a_window() {
    assert_eq!(after_hand_back(HandBack::Restore, true, 2), None);
    // The user picked another window of theirs meanwhile.
    assert_eq!(after_hand_back(HandBack::Leave, false, 1), None);
    // The user's window is focused again: kept as before any failure.
    assert_eq!(after_hand_back(HandBack::Keep, false, 2), Some(0));
}

#[test]
fn without_a_failure_a_hand_back_waits_as_before() {
    assert_eq!(after_hand_back(HandBack::Restore, true, 0), None);
    assert_eq!(after_hand_back(HandBack::Keep, false, 0), Some(0));
    assert_eq!(after_hand_back(HandBack::Retry, false, 0), Some(0));
    assert_eq!(after_hand_back(HandBack::Leave, false, 0), None);
}
